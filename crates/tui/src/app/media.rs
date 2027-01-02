//! STL/OBJ/3MF models and video in the conversation and in a viewer popup, on rano's canvas.
//!
//! rano renders a model or a video frame into a pixel canvas and hands back the kitty bytes; this
//! module is letibot's half: which rows carry a piece of media, loading and probing the source off
//! the frame, the canvas the card and the popup each own, and the raw terminal events the viewer
//! takes while it is open. See `docs/media-viewer.md` for the route and why rano owns the pixels.

use super::*;
use letibot_transcript::{TranscriptItem, UserPart};
use rano::media::StlViewer;
use rano::media::stl::Mesh;
use rano::media::stlview::Action as StlAction;
use rano::media::video::{self, Action as VideoAction, FfmpegSource, Player};
use rano::term::canvas::{Anchor, Canvas, Options as CanvasOptions};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A row that names a picture by blob id gets its bytes from this box's store, which is the
/// daemon's: every reader of the row then draws it as a row that carried them. One that is not
/// here stays a reference and draws its summary line.
pub(crate) fn item_from_local_store(item: &mut TranscriptItem) {
    if letibot_transcript::blob::names_blob_bytes(item) {
        letibot_transcript::blob::hydrate_item(item, u64::MAX);
    }
}

/// A picture a command printed, from a row stored as text: the whole output is read from this box
/// when the row was cut to its two ends.
fn printed_picture(item: &mut TranscriptItem) {
    const MOST: u64 = 16 << 20;
    if let TranscriptItem::ToolResult { payload, media, .. } = item
        && let Some(mut read) = letibot_transcript::printed::pictures(payload)
    {
        if read.media.is_none()
            && let Some(seam) = payload
                .lines()
                .find_map(letibot_transcript::seam::Seam::parse)
            && let Some(whole) = letibot_transcript::blob::read(&seam.hash, MOST)
            && let Ok(whole) = String::from_utf8(whole)
            && let Some(again) = letibot_transcript::printed::pictures(&whole)
            && again.media.is_some()
        {
            read = again;
        }
        *payload = read.payload;
        if media.is_none() {
            *media = read.media;
        }
    }
}

/// A row as this head holds it: its pictures read, and a payload past what a stored row may hold
/// cut to that. A handful of megabyte rows would otherwise be the whole window.
pub(crate) fn hold_item(item: &mut TranscriptItem) {
    item_from_local_store(item);
    printed_picture(item);
    if let TranscriptItem::ToolResult { name, payload, .. } = item {
        let cap = letibot_transcript::stored::cap_for(name);
        if payload.len() > cap {
            *payload = letibot_transcript::stored::clip_to_cap(
                payload,
                cap,
                "the session's store holds the rest",
            );
        }
    }
}

pub(crate) fn hold_rows(rows: &mut [letibot_sessionlog::view::SnapshotItem]) {
    for item in rows.iter_mut().filter_map(|r| r.item.as_mut()) {
        hold_item(item);
    }
}

/// The local file a row's video or model blob is, when this box holds it: what a card reads in
/// place of the workspace path, which for a remote session is on the other machine.
fn blob_source(
    blobs: &[letibot_transcript::blob::BlobRef],
) -> Option<(MediaKind, String, PathBuf)> {
    blobs.iter().find_map(|b| {
        let kind = match b.kind.as_str() {
            "video" => MediaKind::Video,
            "model" => {
                model_kind_of_mime(&b.mime).or_else(|| b.name.as_deref().and_then(kind_of_name))?
            }
            _ => return None,
        };
        let path = letibot_transcript::blob::path_of(&b.id)?;
        let name = b.name.clone().unwrap_or_else(|| {
            let ext = match kind {
                MediaKind::Model(f) => f.label(),
                MediaKind::Video => "mp4",
            };
            format!("{}.{ext}", &b.id[..12])
        });
        Some((kind, name, path))
    })
}

/// What names one card: the row that carries the media, and which part of it. A tool result
/// carries one (`0`); a prompt may carry several files.
pub(crate) type MediaKey = (String, usize);

/// Which model format a file is, decided by its name or its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelFormat {
    Stl,
    Obj,
    ThreeMf,
}

impl ModelFormat {
    fn label(self) -> &'static str {
        match self {
            ModelFormat::Stl => "stl",
            ModelFormat::Obj => "obj",
            ModelFormat::ThreeMf => "3mf",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Model(ModelFormat),
    Video,
}

/// Where the bytes are: a path the head reads for a model and hands to ffmpeg for a video, or the
/// bytes a row already carries as a `data:` reference.
#[derive(Debug, Clone)]
pub(crate) enum Source {
    Path(PathBuf),
    Bytes(Arc<Vec<u8>>),
}

#[derive(Debug, Clone)]
pub(crate) struct MediaSpec {
    pub(crate) name: String,
    pub(crate) kind: MediaKind,
    pub(crate) source: Source,
    /// Whether a name or a mime claims this media, as opposed to a guess made from its bytes.
    /// A guess that fails to load leaves an ordinary file behind; only a claim may show the
    /// parser's words.
    pub(crate) claimed: bool,
}

/// The facts a model's chip and status line state, read from the parsed mesh.
#[derive(Debug, Clone)]
pub(crate) struct ModelInfo {
    pub(crate) facets: usize,
    pub(crate) size: [f32; 3],
    pub(crate) bytes: u64,
}

/// The facts a video's chip states, before any frame is decoded.
#[derive(Debug, Clone, Default)]
pub(crate) struct VideoFacts {
    pub(crate) duration: Option<f64>,
    pub(crate) px: Option<(u32, u32)>,
    pub(crate) bytes: u64,
}

/// What renders one card's pixels into its canvas.
pub(crate) enum CardView {
    Model(Box<StlViewer>),
    Video {
        player: Box<Player<FfmpegSource>>,
        framed: bool,
        path: Option<PathBuf>,
    },
}

/// One card in the conversation: its source, what has been loaded of it, the canvas the terminal's
/// placeholders are filled from and the viewer that draws into it.
pub(crate) struct MediaCard {
    pub(crate) key: MediaKey,
    pub(crate) spec: MediaSpec,
    pub(crate) model: Option<ModelInfo>,
    pub(crate) video: VideoFacts,
    pub(crate) loaded: bool,
    pub(crate) failed: Option<String>,
    pub(crate) canvas: Option<Canvas>,
    pub(crate) view: Option<CardView>,
    /// The box `(cols, rows, left, top)` last presented, so a frame that moved nothing sends
    /// nothing and a box that changed is placed again.
    pub(crate) presented: Option<(u32, u32, u32, u32)>,
    /// Whether the canvas has been drawn into at least once (a model rendered, a video's first
    /// frame landed). A blank canvas is not sent.
    pub(crate) has_picture: bool,
    pub(crate) last_ms: u64,
}

impl MediaCard {
    fn new(key: MediaKey, spec: MediaSpec) -> MediaCard {
        MediaCard {
            key,
            spec,
            model: None,
            video: VideoFacts::default(),
            loaded: false,
            failed: None,
            canvas: None,
            view: None,
            presented: None,
            has_picture: false,
            last_ms: 0,
        }
    }

    pub(crate) fn bytes_said(&self) -> u64 {
        if let Some(m) = &self.model {
            return m.bytes;
        }
        if self.video.bytes > 0 {
            return self.video.bytes;
        }
        match &self.spec.source {
            Source::Path(p) => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
            Source::Bytes(b) => b.len() as u64,
        }
    }

    /// The one line a terminal without kitty graphics gets: the name, the size and the thing a
    /// reader wants before opening it - the bounding box for a model, the length for a video.
    pub(crate) fn chip_line(&self) -> String {
        let size = size_said(self.bytes_said());
        let glyph = match self.spec.kind {
            MediaKind::Model(_) => "▣",
            MediaKind::Video => "▶",
        };
        let name = &self.spec.name;
        if let Some(why) = &self.failed {
            if self.shows_failure() {
                return format!("{glyph} {name} · {size} · {why}");
            }
            // A model guessed from loose bytes that would not parse was never a model: name
            // and size, no glyph and none of the parser's words.
            return format!("{name} · {size}");
        }
        match self.spec.kind {
            MediaKind::Model(format) => match &self.model {
                Some(m) => format!(
                    "{glyph} {name} · {} · {size} · {} facets · {:.1} x {:.1} x {:.1} mm",
                    format.label(),
                    m.facets,
                    m.size[0],
                    m.size[1],
                    m.size[2]
                ),
                None => format!("{glyph} {name} · {} · {size} · opening…", format.label()),
            },
            MediaKind::Video => format!(
                "{glyph} {name} · {size} · {}",
                duration_said(self.video.duration)
            ),
        }
    }

    /// Whether a failed load is the reader's news. A name or a mime that claimed this media owns
    /// the reason it did not load, and so does a video, whose magic bytes are a claim in
    /// themselves; a model guessed from loose text is just a file when it does not parse.
    pub(crate) fn shows_failure(&self) -> bool {
        self.failed.is_some() && (self.spec.claimed || matches!(self.spec.kind, MediaKind::Video))
    }

    /// The two lines under the picture: what it is, then the door into the viewer.
    pub(crate) fn status(&self, cols: usize) -> [String; 2] {
        let clip = |s: String| rano::term::canvas::clip(&s, cols);
        match (&self.view, &self.model) {
            (Some(CardView::Model(_)), Some(m)) => [
                clip(format!(
                    " {}   {} facets   {:.1} x {:.1} x {:.1} mm",
                    self.spec.name, m.facets, m.size[0], m.size[1], m.size[2]
                )),
                clip(" click or enter opens the viewer".to_string()),
            ],
            (Some(CardView::Video { player, .. }), _) => {
                let st = player.status(cols);
                [
                    clip(st[1].trim_start().to_string()),
                    clip(" click or enter plays".into()),
                ]
            }
            _ => [clip(self.chip_line()), clip(String::new())],
        }
    }

    /// Whether the card has a canvas whose placeholder rows the frame can draw.
    pub(crate) fn picture(&self) -> Option<&Canvas> {
        self.canvas.as_ref().filter(|_| self.failed.is_none())
    }
}

/// Where a card was drawn inside its row: the lines before it and how many it took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Where {
    pub(crate) at: usize,
    pub(crate) lines: usize,
}

/// Every card this head holds, and where the last frame drew each one. The drawing side reads the
/// cards and records geometry through a `&`, hence the `RefCell` - the same bargain `PdfCards` makes.
#[derive(Default)]
pub(crate) struct MediaCards {
    pub(crate) cards: BTreeMap<MediaKey, MediaCard>,
    pub(crate) drawn: RefCell<BTreeMap<MediaKey, Where>>,
}

impl MediaCards {
    pub(crate) fn card(&self, item_id: &str, part: usize) -> Option<&MediaCard> {
        self.cards.get(&(item_id.to_string(), part))
    }

    pub(crate) fn place(&self, item_id: &str, part: usize, at: Where) {
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.insert((item_id.to_string(), part), at);
        }
    }

    /// Forget the cards whose rows left the transcript, returning the image ids the terminal still
    /// holds so the caller can delete them.
    pub(crate) fn retain_rows(&mut self, held: &std::collections::HashSet<String>) -> Vec<u32> {
        let gone: Vec<MediaKey> = self
            .cards
            .keys()
            .filter(|(id, _)| !held.contains(id))
            .cloned()
            .collect();
        let mut ids = Vec::new();
        for key in gone {
            if let Some(card) = self.cards.remove(&key)
                && card.presented.is_some()
            {
                ids.push(card_id(&key));
            }
        }
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.retain(|(id, _), _| held.contains(id));
        }
        ids
    }
}

/// Where the viewer popup's picture region is on the screen, in cells: the body's top-left cell
/// and its size. The frame records it; the clock lays the viewer's canvas out to it and presents
/// the picture at that cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerArea {
    pub(crate) row: u32,
    pub(crate) col: u32,
    pub(crate) cols: u32,
    pub(crate) rows: u32,
}

pub(crate) enum Viewer {
    Model { viewer: Box<StlViewer> },
    Video { player: Box<Player<FfmpegSource>> },
}

/// The popup's own viewer: one canvas at the cursor, one model or one player.
pub(crate) struct MediaViewer {
    pub(crate) name: String,
    pub(crate) canvas: Canvas,
    pub(crate) view: Option<Viewer>,
    pub(crate) failed: Option<String>,
    pub(crate) area: Option<ViewerArea>,
    pub(crate) presented: Option<(u32, u32, u32, u32)>,
    pub(crate) dirty: bool,
    pub(crate) last_ms: u64,
}

impl MediaViewer {
    pub(crate) fn status(&self, cols: usize) -> [String; 2] {
        let clip = |s: String| rano::term::canvas::clip(&s, cols);
        match (&self.view, &self.failed) {
            (Some(Viewer::Model { viewer }), _) => viewer.status(cols),
            (Some(Viewer::Video { player, .. }), _) => player.status(cols),
            _ => [
                clip(self.name.clone()),
                clip(" esc closes · needs a kitty-protocol terminal".into()),
            ],
        }
    }

    fn busy(&self) -> bool {
        match &self.view {
            Some(Viewer::Model { viewer }) => viewer.spinning(),
            Some(Viewer::Video { player }) => player.playing(),
            None => false,
        }
    }

    /// Lay out, advance and present the viewer's picture. Returns whether a picture was presented.
    pub(crate) fn pump(
        &mut self,
        now: f64,
        now_ms: u64,
        proto: rano::term::Proto,
        cell: Option<(u32, u32)>,
        uploads: &mut Vec<Vec<u8>>,
    ) -> bool {
        let Some(area) = self.area else {
            return false;
        };
        if self.failed.is_some()
            || !matches!(
                proto,
                rano::term::Proto::Kitty | rano::term::Proto::KittyPassthrough
            )
        {
            return false;
        }
        let laid = self.canvas.layout(area.cols, area.rows, cell);
        let boxed = placed_box(&self.canvas);
        let mut changed = laid || self.dirty;
        match &mut self.view {
            Some(Viewer::Model { viewer }) => {
                let dt = ((now_ms.saturating_sub(self.last_ms)) as f32 / 1000.0).min(0.1);
                if self.last_ms != 0 && dt > 0.0 {
                    viewer.step(dt);
                }
                if laid {
                    viewer.mark_dirty();
                }
                if viewer.render(&mut self.canvas) {
                    changed = true;
                }
            }
            Some(Viewer::Video { player, .. }) => {
                if laid {
                    let pos = player.position();
                    player.resize(&self.canvas, now);
                    if !player.playing() {
                        // A paused player takes no frames: a seek asks for the one at the new size.
                        player.seek(pos, now);
                    }
                }
                if player.tick(now, &mut self.canvas) {
                    changed = true;
                }
                if let Some(m) = player.message() {
                    self.failed = Some(m.to_string());
                }
            }
            None => {}
        }
        self.last_ms = now_ms;
        if changed || self.presented != Some(boxed) {
            uploads.push(self.canvas.present_at(proto, area.row, area.col));
            self.presented = Some(boxed);
            self.dirty = false;
            return true;
        }
        false
    }
}

fn placed_box(c: &Canvas) -> (u32, u32, u32, u32) {
    let p = c.placed();
    (p.cols, p.rows, p.left, p.top)
}

/// A model's or a video's image id, in its own space so it cannot collide with a picture row's.
pub(crate) fn card_id(key: &MediaKey) -> u32 {
    rano::term::graphics::image_id(&format!("media:{}#{}", key.0, key.1))
}

pub(crate) fn viewer_id(key: &MediaKey) -> u32 {
    rano::term::graphics::image_id(&format!("media:{}#{}:view", key.0, key.1))
}

/// The placeholders' box the card lays out in at this transcript width: the same half-width box
/// pictures use, a fixed share of its width in rows.
pub(crate) fn card_box(width: usize) -> (u32, u32) {
    let cols = rano::term::graphics::image_box(width);
    let rows = (cols / 3)
        .clamp(6, 16)
        .min(rano::term::graphics::IMAGE_MAX_ROWS);
    (cols, rows)
}

/// `1.4 MiB` / `92 KiB` / `9 B`, the same shape a chip and a card report a file's size in.
pub(crate) fn size_said(bytes: u64) -> String {
    const K: u64 = 1024;
    if bytes >= K * K {
        format!("{:.1} MiB", bytes as f64 / (K * K) as f64)
    } else if bytes >= K {
        format!("{} KiB", bytes / K)
    } else {
        format!("{bytes} B")
    }
}

/// A video's length as `m:ss`, or `…` while ffprobe has not answered.
pub(crate) fn duration_said(d: Option<f64>) -> String {
    match d {
        Some(s) if s.is_finite() && s > 0.0 => video::probe::format_time(s),
        _ => "…".to_string(),
    }
}

/// The kind of media a name claims: the extension decides, in either case.
pub(crate) fn kind_of_name(name: &str) -> Option<MediaKind> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "stl" => Some(MediaKind::Model(ModelFormat::Stl)),
        "obj" => Some(MediaKind::Model(ModelFormat::Obj)),
        "3mf" => Some(MediaKind::Model(ModelFormat::ThreeMf)),
        "mp4" | "m4v" | "webm" | "mkv" => Some(MediaKind::Video),
        _ => None,
    }
}

/// The kind of media bytes say they are, without trusting the name: the signatures first, then a
/// real STL parse (a binary STL has no magic, and an ASCII one is only a header plus vertices).
pub(crate) fn kind_of_bytes(bytes: &[u8]) -> Option<MediaKind> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some(MediaKind::Video);
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(MediaKind::Video);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return Some(MediaKind::Model(ModelFormat::ThreeMf));
    }
    if rano::media::stl::parse(bytes).is_ok() {
        return Some(MediaKind::Model(ModelFormat::Stl));
    }
    if looks_like_obj(bytes) {
        return Some(MediaKind::Model(ModelFormat::Obj));
    }
    None
}

/// Whether a file's bytes may speak for it at all: a name that says nothing (no extension) or
/// one that claims a model or a video. Any other extension - `rs`, `go`, `py`, `md`, `json`,
/// and everything else that is not a model or video one - says what the file is, and a source
/// file is never re-read as a mesh because one of its lines happens to start `f `.
fn bytes_may_speak(name: &str) -> bool {
    let name = name.rsplit('/').next().unwrap_or(name);
    kind_of_name(name).is_some() || !name.contains('.')
}

/// The doc's rule: a name that ends `.stl`/`.obj`/`.3mf`/video extension, or bytes that say what
/// they are - bytes only for a file whose name does not already answer (see `bytes_may_speak`).
/// Bytes win when both speak, because a name is a claim and a header is not.
pub(crate) fn kind_of(name: &str, bytes: Option<&[u8]>) -> Option<MediaKind> {
    if bytes_may_speak(name)
        && let Some(kind) = bytes.and_then(kind_of_bytes)
    {
        return Some(kind);
    }
    kind_of_name(name)
}

/// A Wavefront OBJ read off its lines as a whole, not off any line that starts `v ` or `f `:
/// three or four-number `v` lines, `f` lines of vertex refs (`i`, `i/t`, `i//n`, `i/t/n`,
/// negatives included), and nine lines in ten that are OBJ statements at all. Loose text - a
/// Go source file quoting a script - fails the ratio and the counts.
pub(crate) fn looks_like_obj(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    if text.contains('\0') {
        return false;
    }
    let (mut verts, mut faces, mut obj, mut seen) = (0usize, 0usize, 0usize, 0usize);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        seen += 1;
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") if obj_vertex(&mut it) => {
                verts += 1;
                obj += 1;
            }
            Some("f") if obj_face(&mut it) => {
                faces += 1;
                obj += 1;
            }
            Some("vt" | "vn" | "l" | "o" | "g" | "s" | "usemtl" | "mtllib") => obj += 1,
            _ => {}
        }
    }
    verts >= 3 && faces >= 1 && obj * 10 >= seen * 9
}

/// A `v` line: three coordinates, or four with the optional weight, all finite numbers.
fn obj_vertex(it: &mut std::str::SplitWhitespace<'_>) -> bool {
    let fields: Vec<&str> = it.collect();
    (fields.len() == 3 || fields.len() == 4)
        && fields
            .iter()
            .all(|f| f.parse::<f32>().is_ok_and(|v| v.is_finite()))
}

/// An `f` line: three or more vertex refs, each `i`, `i/t`, `i//n` or `i/t/n`.
fn obj_face(it: &mut std::str::SplitWhitespace<'_>) -> bool {
    let mut n = 0;
    for tok in it {
        let mut parts = tok.split('/');
        let head = match parts.next().and_then(|h| h.parse::<i64>().ok()) {
            Some(i) => i,
            None => return false,
        };
        if head == 0 || !parts.all(|p| p.is_empty() || p.parse::<i64>().is_ok_and(|i| i != 0)) {
            return false;
        }
        n += 1;
    }
    n >= 3
}

/// Parse a model of the format its name or bytes gave, into rano's triangle mesh.
pub(crate) fn parse_model(format: ModelFormat, bytes: &[u8]) -> Result<Mesh, String> {
    match format {
        ModelFormat::Stl => rano::media::stl::parse(bytes).map_err(|e| e.to_string()),
        ModelFormat::Obj => parse_obj(bytes),
        ModelFormat::ThreeMf => parse_3mf(bytes),
    }
}

/// Wavefront OBJ: `v` lines and `f` faces (triangles and quads, `i`, `i/t`, `i//n` and negative
/// indices). Normals are derived from the winding, because an OBJ's `vn` is not an STL's facet
/// normal and flat shading wants one per facet.
fn parse_obj(bytes: &[u8]) -> Result<Mesh, String> {
    use rano::media::math3d::Vec3;
    use rano::media::stl::Triangle;
    let text = std::str::from_utf8(bytes).map_err(|_| "not a UTF-8 OBJ".to_string())?;
    let mut verts: Vec<Vec3> = Vec::new();
    let mut tris: Vec<Triangle> = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let mut n = [0.0f32; 3];
                let mut ok = true;
                for slot in &mut n {
                    match it.next().and_then(|s| s.parse::<f32>().ok()) {
                        Some(v) if v.is_finite() => *slot = v,
                        _ => ok = false,
                    }
                }
                if ok {
                    verts.push(Vec3::new(n[0], n[1], n[2]));
                }
            }
            Some("f") => {
                let mut idx = Vec::new();
                for tok in it {
                    let head = tok.split('/').next().unwrap_or("");
                    let Ok(raw) = head.parse::<i64>() else {
                        idx.clear();
                        break;
                    };
                    let i = if raw > 0 {
                        raw - 1
                    } else if raw < 0 {
                        verts.len() as i64 + raw
                    } else {
                        idx.clear();
                        break;
                    };
                    if i < 0 || i as usize >= verts.len() {
                        idx.clear();
                        break;
                    }
                    idx.push(i as usize);
                }
                for k in 1..idx.len().saturating_sub(1) {
                    let (a, b, c) = (verts[idx[0]], verts[idx[k]], verts[idx[k + 1]]);
                    let normal = (b - a).cross(c - a).normalize();
                    tris.push(Triangle {
                        normal,
                        v: [a, b, c],
                    });
                }
            }
            _ => {}
        }
    }
    finish_mesh(tris, "the OBJ has no faces")
}

/// 3MF: a zip archive carrying `3D/3dmodel.model` (XML). Vertices and triangles are read with a
/// tag scanner; the model's `unit` scales the coordinates to the millimetres a card states.
fn parse_3mf(bytes: &[u8]) -> Result<Mesh, String> {
    use rano::media::math3d::Vec3;
    use rano::media::stl::Triangle;
    let reader = std::io::Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(reader).map_err(|e| format!("not a 3MF archive: {e}"))?;
    let mut name = None;
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        let n = entry.name().to_string();
        if n.eq_ignore_ascii_case("3D/3dmodel.model") {
            name = Some(n);
            break;
        }
        if n.to_ascii_lowercase().ends_with(".model") {
            name = Some(n);
        }
    }
    let name = name.ok_or("the 3MF has no 3D model part")?;
    let mut xml = String::new();
    {
        use std::io::Read;
        let mut entry = archive.by_name(&name).map_err(|e| format!("{name}: {e}"))?;
        let cap = 64 * 1024 * 1024u64;
        entry
            .by_ref()
            .take(cap)
            .read_to_string(&mut xml)
            .map_err(|e| format!("{name}: {e}"))?;
    }
    let mut scale = 1.0f32;
    let mut verts: Vec<Vec3> = Vec::new();
    let mut tris: Vec<Triangle> = Vec::new();
    let mut at = 0usize;
    while let Some(open) = xml[at..].find('<') {
        let start = at + open;
        let Some(close) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start..=start + close];
        at = start + close + 1;
        let tag = tag.trim_end_matches('>');
        if tag.starts_with("<model") {
            if let Some(u) = attr(tag, "unit") {
                scale = match u {
                    "micron" => 0.001,
                    "millimeter" => 1.0,
                    "centimeter" => 10.0,
                    "inch" => 25.4,
                    "foot" => 304.8,
                    "meter" => 1000.0,
                    _ => 1.0,
                };
            }
        } else if tag.starts_with("<vertex") {
            let f = |k: &str| attr(tag, k).and_then(|s| s.parse::<f32>().ok());
            if let (Some(x), Some(y), Some(z)) = (f("x"), f("y"), f("z"))
                && x.is_finite()
                && y.is_finite()
                && z.is_finite()
            {
                verts.push(Vec3::new(x * scale, y * scale, z * scale));
            }
        } else if tag.starts_with("<triangle") {
            let idx = |k: &str| attr(tag, k).and_then(|s| s.parse::<usize>().ok());
            if let (Some(a), Some(b), Some(c)) = (idx("v1"), idx("v2"), idx("v3"))
                && a < verts.len()
                && b < verts.len()
                && c < verts.len()
            {
                let (va, vb, vc) = (verts[a], verts[b], verts[c]);
                let normal = (vb - va).cross(vc - va).normalize();
                tris.push(Triangle {
                    normal,
                    v: [va, vb, vc],
                });
            }
        }
    }
    finish_mesh(tris, "the 3MF has no mesh triangles")
}

/// One XML attribute value from a tag's text (`x="1.0"`).
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pat = format!("{name}=\"");
    let at = tag.find(&pat)? + pat.len();
    let rest = &tag[at..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// A triangle soup finished into rano's [`Mesh`]: bounds and unit normals, and no NaN coordinate.
fn finish_mesh(mut tris: Vec<rano::media::stl::Triangle>, empty: &str) -> Result<Mesh, String> {
    use rano::media::math3d::Vec3;
    tris.retain(|t| {
        t.v.iter()
            .all(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
    });
    if tris.is_empty() {
        return Err(empty.to_string());
    }
    let mut min = Vec3::splat(f32::MAX);
    let mut max = Vec3::splat(-f32::MAX);
    for t in &mut tris {
        for p in t.v {
            min = min.min(p);
            max = max.max(p);
        }
        if t.normal.length_sq() < 1e-12 {
            t.normal = t.geometric_normal();
        }
        t.normal = t.normal.normalize();
    }
    Ok(Mesh {
        triangles: tris,
        min,
        max,
    })
}

impl App {
    /// Walk the transcript and make sure every model or video it carries has a card entry. Runs
    /// before the frame draws, so the drawing side only ever reads: detection is the name or the
    /// media's type, and the file is not read here.
    pub(crate) fn prepare_media_cards(&mut self) {
        let mut specs: Vec<(MediaKey, MediaSpec)> = Vec::new();
        let mut sniff: Vec<(MediaKey, String, PathBuf)> = Vec::new();
        let mut targets: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for it in &self.items {
            let Some(item) = it.item.as_ref() else {
                continue;
            };
            match item {
                TranscriptItem::Assistant { tool_calls, .. } => {
                    targets.clear();
                    for c in tool_calls {
                        targets.insert(
                            c.id.clone(),
                            letibot_sessionlog::display_target(&c.arguments),
                        );
                    }
                }
                TranscriptItem::User { parts, .. } => {
                    for (k, p) in parts.iter().enumerate() {
                        let UserPart::FileRef { path, .. } = p else {
                            continue;
                        };
                        let name = file_name_of(path);
                        let path = self.media_path(path);
                        let named = kind_of_name(&name);
                        let kind = named.or_else(|| {
                            self.media_seen
                                .get(&path.display().to_string())
                                .copied()
                                .flatten()
                        });
                        if let Some(kind) = kind {
                            specs.push((
                                (it.item_id.clone(), k),
                                MediaSpec {
                                    name,
                                    kind,
                                    source: Source::Path(path),
                                    claimed: named.is_some(),
                                },
                            ));
                        } else if bytes_may_speak(&name)
                            && !self.media_seen.contains_key(&path.display().to_string())
                            && path.is_file()
                        {
                            sniff.push(((it.item_id.clone(), k), name, path));
                        }
                    }
                }
                TranscriptItem::ToolResult {
                    call_id,
                    media,
                    blobs,
                    ..
                } => {
                    if let Some((kind, name, path)) = blob_source(blobs) {
                        specs.push((
                            (it.item_id.clone(), 0),
                            MediaSpec {
                                name,
                                kind,
                                source: Source::Path(path),
                                // The blob's row says "model"/"video": a claim by mime.
                                claimed: true,
                            },
                        ));
                        continue;
                    }
                    let target = targets.get(call_id).cloned().unwrap_or_default();
                    let name = file_name_of(&target);
                    let path = self.media_path(&target);
                    let named = kind_of_name(&name);
                    let kind = named.or_else(|| {
                        self.media_seen
                            .get(&path.display().to_string())
                            .copied()
                            .flatten()
                    });
                    if let Some(kind) = kind {
                        if path.is_file() {
                            specs.push((
                                (it.item_id.clone(), 0),
                                MediaSpec {
                                    name,
                                    kind,
                                    source: Source::Path(path),
                                    claimed: named.is_some(),
                                },
                            ));
                            continue;
                        }
                    } else if bytes_may_speak(&name)
                        && !self.media_seen.contains_key(&path.display().to_string())
                        && path.is_file()
                    {
                        sniff.push(((it.item_id.clone(), 0), name.clone(), path));
                    }
                    if let Some(m) = media {
                        let kind = if m.mime.starts_with("video/") {
                            Some(MediaKind::Video)
                        } else if m.mime.starts_with("model/") {
                            model_kind_of_mime(&m.mime)
                        } else {
                            None
                        };
                        if let Some(kind) = kind
                            && let Some((_, payload)) = m.data_ref.split_once(";base64,")
                        {
                            let bytes = letibot_transcript::media::decode_base64(payload);
                            let name = if name.is_empty() {
                                format!(
                                    "media.{}",
                                    match kind {
                                        MediaKind::Model(f) => f.label(),
                                        MediaKind::Video => "mp4",
                                    }
                                )
                            } else {
                                name
                            };
                            specs.push((
                                (it.item_id.clone(), 0),
                                MediaSpec {
                                    name,
                                    kind,
                                    source: Source::Bytes(Arc::new(bytes)),
                                    // The row's own mime names the media.
                                    claimed: true,
                                },
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        for (key, name, path) in sniff {
            let kind = sniff_model_bytes(&path);
            self.media_seen.insert(path.display().to_string(), kind);
            if let Some(kind) = kind {
                specs.push((
                    key,
                    MediaSpec {
                        name,
                        kind,
                        source: Source::Path(path),
                        // A guess off the bytes alone: the name said nothing about media.
                        claimed: false,
                    },
                ));
            }
        }
        for (key, spec) in specs {
            self.media_cards
                .cards
                .entry(key.clone())
                .or_insert_with(|| MediaCard::new(key, spec));
        }
    }

    pub(crate) fn media_path(&self, path: &str) -> PathBuf {
        let p = Path::new(path);
        if p.is_absolute() || self.wiring.workspace.is_empty() {
            p.to_path_buf()
        } else {
            Path::new(&self.wiring.workspace).join(p)
        }
    }

    /// Load, lay out, render and present every card the last frame drew, then the popup's viewer.
    /// Called on the clock and never on the frame: parsing a model and spawning a decoder are not
    /// a frame's work.
    pub(crate) fn pump_media(&mut self) {
        let onscreen: std::collections::HashSet<MediaKey> = self
            .media_rows
            .iter()
            .filter_map(|(_, i)| self.media_refs.get(*i).cloned())
            .collect();
        let now_ms = self.now_ms;
        let now = now_ms as f64 / 1000.0;
        let (width, cell, proto, images) =
            (self.cfg.width, self.cell_px, self.proto, self.cfg.images);
        let mut uploads: Vec<Vec<u8>> = Vec::new();
        let mut changed = false;
        for (key, card) in self.media_cards.cards.iter_mut() {
            let visible = onscreen.contains(key);
            if card.pump(
                visible,
                now,
                now_ms,
                width,
                cell,
                proto,
                images,
                &mut uploads,
            ) {
                changed = true;
            }
        }
        if let Some(v) = self.media_viewer.as_mut() {
            v.pump(now, now_ms, proto, cell, &mut uploads);
        }
        if changed {
            self.invalidate_history();
            self.media_frame = true;
        }
        self.image_uploads.extend(uploads);
    }

    /// The rows of the model and video cards on this window, as `(row of the window, key)`: the
    /// sibling of `mermaid_rows_in`, read off the same spans and the draw's own `drawn` record.
    pub(crate) fn media_rows_in(&self, start: usize, end: usize) -> Vec<(usize, MediaKey)> {
        let end = end.min(self.hist_lines.len());
        let Ok(drawn) = self.media_cards.drawn.try_borrow() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (key, w) in drawn.iter() {
            let Some(span) = self.span_for(&key.0) else {
                continue;
            };
            for line in span.at + w.at..span.at + w.at + w.lines {
                if line >= start && line < end {
                    out.push((line - start, key.clone()));
                }
            }
        }
        out.sort_by_key(|(y, _)| *y);
        out
    }

    /// The popup's viewer is open and takes the raw terminal events.
    pub(crate) fn media_popup_open(&self) -> bool {
        self.diff_popup
            .as_ref()
            .is_some_and(|p| matches!(p.body, diff_popup::PopupBody::Media { .. }))
    }

    /// Open one card's viewer in the popup: the same bytes, interactive, on a canvas at the cursor.
    pub(crate) fn open_media_viewer(&mut self, key: &MediaKey) {
        if !self.media_cards.cards.contains_key(key) {
            return;
        }
        // A guess at a model that would not parse is an ordinary file: there is no viewer in it.
        if self
            .media_cards
            .card(&key.0, key.1)
            .is_some_and(|c| c.failed.is_some() && !c.shows_failure())
        {
            return;
        }
        self.pump_media();
        let Some(card) = self.media_cards.cards.get(key) else {
            return;
        };
        let (name, kind) = (card.spec.name.clone(), card.spec.kind);
        let id = viewer_id(key);
        let mut canvas = Canvas::new(CanvasOptions {
            id,
            anchor: Anchor::AtCursor,
            ..CanvasOptions::default()
        });
        let mut failed = card.failed.clone();
        let mut view: Option<Viewer> = None;
        match kind {
            MediaKind::Model(_) => {
                if let Some(CardView::Model(card_view)) = &card.view {
                    match StlViewer::new(name.clone(), card_view.mesh().clone()) {
                        Ok(mut v) => {
                            v.set_orbit(rano::media::math3d::Orbit {
                                yaw: 0.7,
                                pitch: 0.3,
                            });
                            view = Some(Viewer::Model {
                                viewer: Box::new(v),
                            });
                        }
                        Err(e) => {
                            failed.get_or_insert_with(|| e.to_string());
                        }
                    };
                } else if failed.is_none() {
                    failed = Some("the model could not be loaded".into());
                }
            }
            MediaKind::Video => {
                let path = video_path(card);
                match path {
                    Some(p) => {
                        if failed.is_none() {
                            match video::open(&p, &mut canvas, 0.0, false) {
                                Ok(player) => {
                                    view = Some(Viewer::Video {
                                        player: Box::new(player),
                                    });
                                }
                                Err(e) => failed = Some(e),
                            }
                        }
                    }
                    None => {
                        failed.get_or_insert_with(|| "the video has no file to play".into());
                    }
                }
            }
        }
        self.open_popup(diff_popup::PopupBody::Media { key: key.clone() });
        self.media_viewer = Some(MediaViewer {
            name,
            canvas,
            view,
            failed,
            area: None,
            presented: None,
            dirty: true,
            last_ms: 0,
        });
    }

    /// One raw terminal event while the popup's viewer is open: the viewer takes keys and the
    /// modified mouse reports the head's own key map drops. Returns whether it closed.
    pub(crate) fn media_event(&mut self, e: &rano::term::Event) {
        let now = self.now_ms as f64 / 1000.0;
        let mut close = false;
        if let Some(v) = self.media_viewer.as_mut() {
            match &mut v.view {
                Some(Viewer::Model { viewer }) => match viewer.handle(e) {
                    StlAction::Close => close = true,
                    StlAction::Redraw => v.dirty = true,
                    _ => {}
                },
                Some(Viewer::Video { player, .. }) => {
                    // A click on the bar's row (the popup's bottom edge) seeks to where it landed.
                    if let rano::term::Event::Mouse(m) = e
                        && matches!(
                            m.kind,
                            rano::term::MouseKind::Press(rano::term::MouseButton::Left)
                        )
                        && let Some(area) = v.area
                        && area.cols > 0
                        && m.y as u32 == area.row + area.rows
                    {
                        let frac = (m.x as f64 - area.col as f64) / area.cols as f64;
                        player.seek_fraction(frac, now);
                        v.dirty = true;
                    }
                    match player.handle(e, now, &mut v.canvas) {
                        VideoAction::Close => close = true,
                        VideoAction::Handled | VideoAction::Ignored => v.dirty = true,
                    }
                }
                None => {
                    if let rano::term::Event::Key(k) = e
                        && (k.code == rano::term::KeyCode::Esc
                            || (k.mods.is_empty()
                                && matches!(k.code, rano::term::KeyCode::Char('q' | 'Q')))
                            || k.mods.ctrl())
                    {
                        close = true;
                    }
                }
            }
        }
        if close {
            self.close_popup();
        }
    }

    /// How long the head's loop may wait for input before the viewer needs a tick, and the
    /// decoder's wake descriptor to poll beside the terminal.
    pub(crate) fn media_wait(&self) -> Option<(Option<RawFd>, Duration)> {
        let now = self.now_ms as f64 / 1000.0;
        let mut best: Option<(Option<RawFd>, Duration)> = None;
        let mut consider = |wake: Option<RawFd>, t: Duration| {
            if best.as_ref().is_none_or(|(_, b)| t < *b) {
                best = Some((wake, t));
            }
        };
        if let Some(v) = self.media_viewer.as_ref() {
            match &v.view {
                Some(Viewer::Model { viewer }) => {
                    if let Some(t) = viewer.wake_in() {
                        consider(None, t);
                    }
                }
                Some(Viewer::Video { player, .. }) => {
                    consider(player.wake_fd(), player.timeout(now));
                }
                None => {}
            }
        }
        for card in self.media_cards.cards.values() {
            if let Some(CardView::Video { player, framed, .. }) = &card.view
                && !framed
            {
                consider(player.wake_fd(), player.timeout(now));
            }
        }
        best
    }

    pub(crate) fn media_busy(&self) -> bool {
        let now = self.now_ms as f64 / 1000.0;
        self.media_viewer.as_ref().is_some_and(|v| v.busy())
            || self.media_cards.cards.values().any(|c| {
                matches!(&c.view, Some(CardView::Video { player, framed, .. }) if !framed && player.timeout(now) < Duration::from_millis(100))
            })
    }
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// What a file's own bytes say it is, for a file whose name says nothing: a whole read up to
/// 16 MiB (an STL parse needs the whole file), or its first page for a signature.
fn sniff_model_bytes(path: &Path) -> Option<MediaKind> {
    use std::io::Read;
    const WHOLE_CAP: u64 = 16 * 1024 * 1024;
    const HEAD: usize = 4096;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    if meta.len() <= WHOLE_CAP {
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.read_to_end(&mut bytes).ok()?;
        kind_of_bytes(&bytes)
    } else {
        let mut head = vec![0u8; HEAD];
        let n = file.read(&mut head).ok()?;
        head.truncate(n);
        kind_of_bytes(&head)
    }
}

fn model_kind_of_mime(mime: &str) -> Option<MediaKind> {
    let format = match mime {
        "model/stl" | "application/sla" | "model/x.stl-ascii" | "model/x.stl-binary" => {
            ModelFormat::Stl
        }
        "model/obj" | "model/x.obj" => ModelFormat::Obj,
        "model/3mf" | "application/vnd.ms-package.3dmanufacturing-3dmodel+xml" => {
            ModelFormat::ThreeMf
        }
        _ => return None,
    };
    Some(MediaKind::Model(format))
}

fn video_path(card: &MediaCard) -> Option<PathBuf> {
    match &card.spec.source {
        Source::Path(p) => Some(p.clone()),
        Source::Bytes(_) => {
            if let Some(CardView::Video { path, .. }) = &card.view {
                return path.clone();
            }
            None
        }
    }
}

impl MediaCard {
    /// Load the source, lay out the canvas and advance the viewer. Returns whether the drawing
    /// changed (the caller invalidates history).
    #[allow(clippy::too_many_arguments)]
    fn pump(
        &mut self,
        visible: bool,
        now: f64,
        now_ms: u64,
        width: usize,
        cell: Option<(u32, u32)>,
        proto: rano::term::Proto,
        images: bool,
        uploads: &mut Vec<Vec<u8>>,
    ) -> bool {
        let mut changed = false;
        if visible && !self.loaded && self.failed.is_none() {
            changed |= self.load(images, width, cell, now);
        }
        let speaks = matches!(
            proto,
            rano::term::Proto::Kitty | rano::term::Proto::KittyPassthrough
        );
        let Some(canvas) = self.canvas.as_mut().filter(|_| self.failed.is_none()) else {
            return changed;
        };
        if !speaks || !images {
            return changed;
        }
        let (cols, rows) = card_box(width);
        let laid = canvas.layout(cols, rows, cell);
        changed |= laid;
        let boxed = placed_box(canvas);
        let mut redraw = laid;
        match self.view.as_mut() {
            Some(CardView::Model(v)) => {
                let dt = ((now_ms.saturating_sub(self.last_ms)) as f32 / 1000.0).min(0.1);
                if self.last_ms != 0 && dt > 0.0 && visible {
                    v.step(dt);
                }
                if laid {
                    v.mark_dirty();
                }
                if visible && v.render(canvas) {
                    redraw = true;
                    self.has_picture = true;
                }
            }
            Some(CardView::Video { player, framed, .. }) => {
                if laid && visible {
                    let pos = player.position();
                    player.resize(canvas, now);
                    if *framed {
                        // The canvas was reallocated at the new box; ask for the frame again.
                        *framed = false;
                        self.has_picture = false;
                        player.seek(pos, now);
                    }
                }
                if visible && !*framed {
                    // The card is a still: show the first frame, then pause. Nothing advances it
                    // until the viewer opens.
                    if !player.playing() {
                        player.toggle_play(now);
                    }
                    if player.tick(now, canvas) {
                        *framed = true;
                        self.has_picture = true;
                        redraw = true;
                        if player.playing() {
                            player.toggle_play(now);
                        }
                    }
                } else if !visible && !*framed && player.playing() {
                    // Off screen before its first frame: do not spin a decoder nobody sees.
                    player.toggle_play(now);
                }
                if visible && let Some(m) = player.message() {
                    self.failed = Some(m.to_string());
                    changed = true;
                }
            }
            None => {}
        }
        self.last_ms = now_ms;
        let box_changed = self.presented != Some(boxed);
        if visible && self.has_picture && (redraw || box_changed) {
            uploads.push(canvas.present(proto));
            self.presented = Some(boxed);
        } else if !visible {
            // A box that moved off-screen is placed again when it is drawn.
            self.presented = None;
        }
        changed
    }

    fn load(&mut self, images: bool, width: usize, cell: Option<(u32, u32)>, now: f64) -> bool {
        self.loaded = true;
        match self.spec.kind {
            MediaKind::Model(format) => {
                let bytes: Vec<u8> = match &self.spec.source {
                    Source::Path(p) => match std::fs::read(p) {
                        Ok(b) => b,
                        Err(e) => {
                            self.failed = Some(format!("could not be read: {e}"));
                            return true;
                        }
                    },
                    Source::Bytes(b) => b.as_ref().clone(),
                };
                let bytes_len = bytes.len() as u64;
                let format = if matches!(format, ModelFormat::Stl) {
                    format
                } else {
                    match kind_of(&self.spec.name, Some(&bytes)) {
                        Some(MediaKind::Model(f)) => f,
                        _ => format,
                    }
                };
                let mesh = match parse_model(format, &bytes) {
                    Ok(m) => m,
                    Err(e) => {
                        self.failed = Some(e);
                        return true;
                    }
                };
                let size = mesh.size();
                self.model = Some(ModelInfo {
                    facets: mesh.triangles.len(),
                    size: [size.x, size.y, size.z],
                    bytes: bytes_len,
                });
                let mut viewer = match StlViewer::new(self.spec.name.clone(), mesh) {
                    Ok(v) => v,
                    Err(e) => {
                        self.failed = Some(e.to_string());
                        return true;
                    }
                };
                // A card is a still at a three-quarter view, so the first render is a shape a
                // reader recognises rather than a flat face.
                viewer.set_orbit(rano::media::math3d::Orbit {
                    yaw: 0.7,
                    pitch: 0.3,
                });
                if images {
                    let canvas = Canvas::new(CanvasOptions {
                        id: card_id(&self.key),
                        anchor: Anchor::Placeholders,
                        ..CanvasOptions::default()
                    });
                    self.canvas = Some(canvas);
                }
                self.view = Some(CardView::Model(Box::new(viewer)));
                true
            }
            MediaKind::Video => {
                let path = match &self.spec.source {
                    Source::Path(p) => p.clone(),
                    Source::Bytes(b) => match self.cache_bytes(b.clone()) {
                        Ok(p) => p,
                        Err(e) => {
                            self.failed = Some(e);
                            return true;
                        }
                    },
                };
                let meta = match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => m,
                    Ok(_) => {
                        self.failed = Some("that is a directory, not a video".into());
                        return true;
                    }
                    Err(e) => {
                        self.failed = Some(format!("could not be read: {e}"));
                        return true;
                    }
                };
                self.video.bytes = meta.len();
                if let Some(ffprobe) = video::which("ffprobe")
                    && let Ok(info) = video::probe(&ffprobe, &path)
                {
                    self.video.duration = Some(info.duration);
                    self.video.px = Some((info.width, info.height));
                }
                if !images {
                    return true;
                }
                let Some(ffmpeg) = video::which("ffmpeg") else {
                    self.failed = Some("ffmpeg is not on PATH".into());
                    return true;
                };
                let Some(ffprobe) = video::which("ffprobe") else {
                    self.failed = Some("ffprobe is not on PATH".into());
                    return true;
                };
                let info = match video::probe(&ffprobe, &path) {
                    Ok(i) => i,
                    Err(e) => {
                        self.failed = Some(e);
                        return true;
                    }
                };
                self.video.duration = Some(info.duration);
                self.video.px = Some((info.width, info.height));
                let (cols, rows) = card_box(width);
                let mut canvas = Canvas::new(CanvasOptions {
                    id: card_id(&self.key),
                    anchor: Anchor::Placeholders,
                    ..CanvasOptions::default()
                });
                // The native size and the region both known before the decoder starts: the
                // scale is on ffmpeg's command line, so a later change restarts it.
                canvas.set_native(self.video.px);
                canvas.layout(cols, rows, cell);
                let fps = if info.fps > 0.0 { info.fps } else { 25.0 };
                let mut source = match FfmpegSource::new(ffmpeg, path.clone(), fps) {
                    Ok(s) => s,
                    Err(e) => {
                        self.failed = Some(e.to_string());
                        return true;
                    }
                };
                if let Err(e) = source.start(canvas.width(), canvas.height(), 0.0) {
                    self.failed = Some(e);
                    return true;
                }
                let player = Player::new(source, info, None, true);
                let _ = now;
                self.canvas = Some(canvas);
                self.view = Some(CardView::Video {
                    player: Box::new(player),
                    framed: false,
                    path: Some(path),
                });
                true
            }
        }
    }

    fn cache_bytes(&self, bytes: Arc<Vec<u8>>) -> Result<PathBuf, String> {
        let dir = crate::app::attachments::attachments_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let ext = if matches!(self.spec.kind, MediaKind::Video) {
            "mp4"
        } else {
            "bin"
        };
        let name = format!(
            "media-{}-{}.{ext}",
            self.spec.name.replace('/', "_"),
            bytes.len()
        );
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, bytes.as_ref())
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(path)
    }
}
