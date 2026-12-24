//! Diagram fences drawn as pictures: mermaid through the render service in `[render]`, draw.io
//! in-process (`app::drawio`), the disk cache keyed by hash(source, theme, width), and the one
//! render in flight. A draw.io file a tool read or wrote takes the same path.
//!
//! Rendering runs in the HEAD, not the daemon. The head is what draws a picture (the kitty
//! protocol is the head's connection to a terminal), the theme is the terminal's own background
//! (`RenderConfig::light`), and the cache is the operator's disk cache - shared by every head and
//! session on the box, so the same diagram is rendered once. The daemon would need a protocol
//! change to hand pictures back and would still not know the terminal's cell box.
//!
//! A render is asked for on the clock and never on the frame, like a PDF page: the worker reads
//! the cache first, then `POST`s to the service and writes the cache, and the head collects the
//! answer on the next tick. Until the picture lands the fence draws as source exactly as before.

use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Which diagram language a card draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Mermaid,
    Drawio,
}

impl Kind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Kind::Mermaid => "mermaid",
            Kind::Drawio => "drawio",
        }
    }
}

/// Tools whose row names a file they read or wrote: the rows a draw.io file card goes under.
pub(crate) fn is_file_tool(name: &str) -> bool {
    ["read", "write", "edit", "multiedit", "multi_edit"]
        .iter()
        .any(|t| name.eq_ignore_ascii_case(t))
}

/// The path a file tool's call named, from its arguments.
pub(crate) fn file_tool_path(arguments: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(arguments).ok()?;
    ["path", "file_path", "filePath"]
        .iter()
        .find_map(|k| v.get(k).and_then(|p| p.as_str()))
        .map(str::to_string)
}

/// What names a fence: the row that carries the reply, and which mermaid fence of it. A row's
/// index is document order, so two fences in one reply are two cards and re-rendering the row
/// finds them again.
pub(crate) type MermaidKey = (String, usize);

/// How long one render may take before the card gives up and says so. The service is a local
/// container with a browser; a request past this is a wedged browser, not a slow diagram.
pub(crate) const TIMEOUT_MS: u64 = 15_000;

/// How many device pixels a cell is assumed wide when the head asks for a picture. The terminal
/// scales the picture into its cell box anyway; this keeps the render sharp without asking the
/// terminal something it may not know, and it is part of the cache key so two widths differ.
const CELL_PX: u32 = 12;

/// The `[render]` table as the head holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Config {
    /// Neither key set: every mermaid fence stays source with a reason.
    #[default]
    Off,
    /// A URL without a token file: the service would answer 401, so nothing is sent.
    MissingToken { url: String },
    /// Both facts: the head may render.
    On { url: String, token_file: String },
}

impl Config {
    pub(crate) fn of(keys: &leticode_config::RenderKeys) -> Config {
        match (
            keys.mermaid_url.as_deref(),
            keys.mermaid_token_file.as_deref(),
        ) {
            (Some(url), Some(token_file)) => Config::On {
                url: url.to_string(),
                token_file: token_file.to_string(),
            },
            (Some(url), None) => Config::MissingToken {
                url: url.to_string(),
            },
            _ => Config::Off,
        }
    }
}

/// A picture the head holds for one fence, ready to draw and to hand to the terminal.
#[derive(Debug, Clone)]
pub(crate) struct Held {
    /// The kitty image id: a hash of the cache key, so the same diagram in two replies is one
    /// upload and a different theme or width is a different image, never stale bytes.
    pub(crate) id: u32,
    /// Pixels, from the PNG's own header: what the cell box keeps its shape from.
    pub(crate) px: (u32, u32),
    /// The PNG, base64: what the picture viewer opens the card into.
    pub(crate) png: Arc<str>,
    /// The cache key it was rendered under: which variant (plain or marked) the card shows.
    pub(crate) ck: String,
}

/// What the head knows about one fence.
#[derive(Debug, Clone)]
pub(crate) enum State {
    /// A render was asked for and has not answered.
    Pending,
    /// The picture, drawn in place of the fence.
    Held(Held),
    /// The one line drawn under the source saying why there is no picture.
    Failed(String),
}

/// Where a picture card was drawn inside its row: the row's lines before the card, and how many
/// the card took. Relative to the row's first line, the way the document card's `Where` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Where {
    pub(crate) at: usize,
    pub(crate) lines: usize,
}

/// What one render is asked for: the source, the theme and the pixel width, and where it goes.
#[derive(Debug, Clone)]
pub(crate) struct MermaidRequest {
    pub(crate) kind: Kind,
    pub(crate) source: String,
    pub(crate) theme: String,
    pub(crate) width: u32,
    pub(crate) url: String,
    pub(crate) token_file: String,
    pub(crate) cache_key: String,
    pub(crate) cache_dir: PathBuf,
    /// A draw.io render's picker marks; a mermaid variant carries its marks in the source.
    pub(crate) marks: Option<crate::app::drawio::Marks>,
}

/// What takes a render: HTTP to the render service in production, a fixture in a test. Runs on a
/// thread of its own, so it must be `Send + Sync`.
pub(crate) type MermaidReader =
    Arc<dyn Fn(&MermaidRequest) -> Result<Vec<u8>, String> + Send + Sync>;

struct Task {
    key: MermaidKey,
    req: MermaidRequest,
    /// This is the left-to-right redraw of a diagram the first render came back too tall for: a
    /// failure of it leaves the picture already shown standing.
    lr: bool,
    /// A redraw with the picker's marks, or back without them: never turned, never the base.
    variant: bool,
}

struct Job {
    key: MermaidKey,
    cache_key: String,
    /// The source this render asked for, as opposed to the fence's own - the LR redraw is not
    /// the same text, and its landing is what tells the card the shape moved.
    source: String,
    lr: bool,
    variant: bool,
    generation: u64,
    started_ms: u64,
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>, String>>,
}

/// Every mermaid card this head holds, the renders queued and in flight, and where the last draw
/// put each card. The drawing side is handed a `&` and records into `drawn` through a `RefCell`,
/// the same bargain `PdfCards` and `Previews` make.
pub(crate) struct MermaidCards {
    config: Config,
    /// Where cached PNGs live: `$XDG_CACHE_HOME/letibot/mermaid`, else `~/.cache/letibot/mermaid`.
    pub(crate) cache_dir: PathBuf,
    cards: BTreeMap<MermaidKey, State>,
    drawn: RefCell<BTreeMap<MermaidKey, Where>>,
    pending: VecDeque<Task>,
    job: Option<Job>,
    /// The configuration the last scan ran under: a change of width, theme, protocol or renderer
    /// invalidates every key and asks again.
    fingerprint: Option<(usize, bool, bool, Config)>,
    generation: u64,
    scanned: usize,
    /// The production reader, or a test's fixture.
    pub(crate) reader: Option<MermaidReader>,
    /// The draw.io renderer when a test replaces it; `drawio::render` otherwise.
    pub(crate) drawio_reader: Option<MermaidReader>,
    /// The draw.io files tool rows carry: the file's name and its page count.
    files: BTreeMap<String, (String, usize)>,
    /// A draw.io file's text, by row: what the picker reads its cells from.
    file_sources: BTreeMap<String, String>,
    /// The source each card's plain picture was drawn from (the LR redraw's when it turned): what
    /// a marked variant is made from and what closing the picker goes back to.
    base: BTreeMap<MermaidKey, (Kind, String)>,
    /// The variant last asked for per card, so a pending one is not asked again every tick.
    asked: BTreeMap<MermaidKey, String>,
    /// The diagram card the keyboard is on, and its element picker.
    pub(crate) focus: Option<crate::app::diagram_sel::Focus>,
    /// What the open picker draws, rebuilt when it changes.
    pub(crate) view: Option<crate::app::diagram_sel::View>,
    /// Cards a marked variant was asked for, until their plain picture is back.
    marked: std::collections::BTreeSet<MermaidKey>,
}

impl Default for MermaidCards {
    fn default() -> Self {
        MermaidCards {
            config: Config::Off,
            cache_dir: default_cache_dir(),
            cards: BTreeMap::new(),
            drawn: RefCell::new(BTreeMap::new()),
            pending: VecDeque::new(),
            job: None,
            fingerprint: None,
            generation: 0,
            scanned: 0,
            reader: None,
            drawio_reader: None,
            files: BTreeMap::new(),
            file_sources: BTreeMap::new(),
            base: BTreeMap::new(),
            asked: BTreeMap::new(),
            focus: None,
            view: None,
            marked: std::collections::BTreeSet::new(),
        }
    }
}

/// `$XDG_CACHE_HOME/letibot/mermaid`, else `~/.cache/letibot/mermaid`, else a temp directory: the
/// render cache is one PNG per fence, shared by every head on the box.
pub(crate) fn default_cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".cache"))
        });
    match base {
        Some(b) => b.join("letibot").join("mermaid"),
        None => std::env::temp_dir().join("letibot-mermaid-cache"),
    }
}

/// The key a picture is cached under: a sha256 of the source, the theme and the pixel width.
/// Hex, so it is a filename on every filesystem.
pub(crate) fn cache_key(source: &str, theme: &str, width: u32) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"letibot-mermaid-v1\0");
    h.update(theme.as_bytes());
    h.update(b"\0");
    h.update(width.to_string().as_bytes());
    h.update(b"\0");
    h.update(source.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The pixel width a diagram is rendered at for a frame `cols` columns wide: the card's own width,
/// times the assumed cell width, so the PNG is as wide as the cells it is drawn in and the text in
/// the diagram stays legible. Bounded so a huge terminal does not ask for a 8000px PNG.
pub(crate) fn width_px(cols: usize) -> u32 {
    (crate::ui::transcript::mermaid::card_width(cols) * CELL_PX).clamp(240, 1600)
}

/// The same diagram drawn left to right, when a top-down flowchart came back too tall to read.
/// A diagram wider than twice its height fits the card; one taller than twice its width (the
/// operator's 960×2658) is a sliver at the card's width whatever the PNG's resolution, and turning
/// the flow sideways is the one change that makes the whole of it fit one card.
///
/// `None` whenever the swap is not safe: another diagram type, a direction that is already
/// horizontal, a source whose first diagram line is not the direction header itself (a config
/// block or a comment in front of it is skipped, the line is rewritten in place).
pub(crate) fn swap_tall_source(source: &str) -> Option<String> {
    let raw: Vec<&str> = source.split_inclusive('\n').collect();
    fn content(line: &str) -> &str {
        line.strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line)
    }
    let mut i = 0usize;
    // Front matter: `---` to a closing `---` or `...`.
    if raw.first().is_some_and(|l| content(l).trim() == "---") {
        i = 1;
        while i < raw.len() && !matches!(content(raw[i]).trim(), "---" | "...") {
            i += 1;
        }
        if i >= raw.len() {
            return None;
        }
        i += 1;
    }
    while i < raw.len() {
        let t = content(raw[i]).trim();
        if t.is_empty() || t.starts_with("%%") {
            i += 1;
            continue;
        }
        break;
    }
    let head = *raw.get(i)?;
    let line = content(head);
    let trimmed = line.trim_start();
    let lead = &line[..line.len() - trimmed.len()];
    let (word, rest) = trimmed.split_once([' ', '\t'])?;
    if !(word.eq_ignore_ascii_case("flowchart") || word.eq_ignore_ascii_case("graph")) {
        return None;
    }
    let gap = rest.len() - rest.trim_start().len();
    let tail = &rest[gap..];
    let dir_len = tail.len()
        - tail
            .trim_start_matches(['T', 't', 'D', 'd', 'B', 'b'])
            .len();
    let (dir, after) = tail.split_at(dir_len);
    if !matches!(dir, "TD" | "TB" | "td" | "tb") {
        return None;
    }
    // Whatever ends the header line must be nothing, a `;` or a comment - anything else and the
    // line is not the direction header this rewrite understands.
    let rest_after = after.trim_start();
    if !(rest_after.is_empty() || rest_after.starts_with(';') || rest_after.starts_with("%%")) {
        return None;
    }
    let eol = &head[line.len()..];
    let mut out = String::with_capacity(source.len() + 1);
    for (k, l) in raw.iter().enumerate() {
        if k == i {
            out.push_str(lead);
            out.push_str(word);
            out.push_str(" LR");
            out.push_str(after);
            out.push_str(eol);
        } else {
            out.push_str(l);
        }
    }
    Some(out)
}

/// The key a picture of `kind` is cached under. Mermaid keys are unchanged; a draw.io key hashes
/// its own tag first so the two languages never share a file.
pub(crate) fn cache_key_of(kind: Kind, source: &str, theme: &str, width: u32) -> String {
    match kind {
        Kind::Mermaid => cache_key(source, theme, width),
        Kind::Drawio => cache_key(&format!("letibot-drawio-v1\0{source}"), theme, width),
    }
}

/// The draw.io reader: in-process, so a request is the renderer's own call.
pub(crate) fn render_drawio(req: &MermaidRequest) -> Result<Vec<u8>, String> {
    match &req.marks {
        Some(m) => crate::app::drawio::render_marked(&req.source, &req.theme, req.width, m),
        None => crate::app::drawio::render(&req.source, &req.theme, req.width),
    }
}

/// What a draw.io file is to the scan: text to render, a PNG export to show as it is, or the
/// reason it is neither.
enum FileFound {
    Text(String),
    Png(Vec<u8>),
    Failed(String),
}

fn read_drawio_file(path: &std::path::Path) -> FileFound {
    let len = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) => return FileFound::Failed(format!("the file is not readable ({e})")),
    };
    if len > crate::app::drawio::MAX_SOURCE as u64 {
        return FileFound::Failed(format!(
            "the file is over {} MiB",
            crate::app::drawio::MAX_SOURCE >> 20
        ));
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return FileFound::Failed(format!("the file is not readable ({e})")),
    };
    if is_png(&bytes) {
        return FileFound::Png(bytes);
    }
    match String::from_utf8(bytes) {
        Ok(t) => FileFound::Text(t),
        Err(_) => FileFound::Failed("the file is neither text nor PNG".to_string()),
    }
}

/// The theme the renderer is asked for, from the terminal's own background.
pub(crate) fn theme_of(light: bool) -> &'static str {
    if light { "light" } else { "dark" }
}

/// A cache file's path.
pub(crate) fn cache_path(dir: &std::path::Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.png"))
}

/// The key a picture that needs no render is held under: a hash of its own bytes.
fn bytes_key(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"letibot-drawio-png-v1\0");
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn is_png(bytes: &[u8]) -> bool {
    letibot_transcript::media::Media::of("mermaid.png", bytes).is_some()
}

/// One cached PNG, if it is a picture this build can send. A truncated or corrupt cache file is a
/// miss, never a picture.
fn read_cache(dir: &std::path::Path, key: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(cache_path(dir, key)).ok()?;
    is_png(&bytes).then_some(bytes)
}

/// Write a PNG into the cache: a temp file beside it and a rename, so a reader never sees half a
/// picture and two heads rendering the same diagram cannot interleave bytes.
fn write_cache(dir: &std::path::Path, key: &str, bytes: &[u8]) {
    if !is_png(bytes) || std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = cache_path(dir, key);
    let tmp = dir.join(format!(
        ".{key}.{}.tiny",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// `~/` against `$HOME`, as the operator writes it in a config file.
fn expand_tilde(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

/// Why a renderer answer is not a picture: the service's JSON error when it named one, the status
/// when it did not, and a sentence for the connection failures a person can act on.
fn http_refusal(code: u16, body: &str) -> String {
    if code == 401 {
        return "the renderer refused the token (401)".to_string();
    }
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .or_else(|| v.get("message"))
                .and_then(|m| m.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| {
            let t = body.trim();
            if t.is_empty() {
                format!("the renderer answered HTTP {code}")
            } else {
                format!("HTTP {code}: {}", t.chars().take(160).collect::<String>())
            }
        });
    format!("renderer: {message}")
}

/// `http://HOST:PORT/PATH` split for `letibot_http::Endpoint`, which speaks HOST:PORT and a path
/// separately.
fn split_url(url: &str) -> Result<(letibot_http::Endpoint, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("`{url}` is not an http:// URL"))?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/render".to_string()),
    };
    let mut ep = letibot_http::Endpoint::parse(authority)?;
    ep.connect_timeout = std::time::Duration::from_secs(3);
    ep.read_timeout = std::time::Duration::from_secs(15);
    Ok((ep, path))
}

/// The production reader: the token from its file, a `POST /render` with the source, theme and
/// width, and the PNG bytes the service answers with. This runs on the worker thread; the cache
/// around it is [`run_render`], not here.
pub(crate) fn render_http(req: &MermaidRequest) -> Result<Vec<u8>, String> {
    let token_path = expand_tilde(&req.token_file);
    let token = std::fs::read_to_string(&token_path)
        .map_err(|e| {
            format!(
                "the token file {} is not readable ({e}) — `[render] mermaid_token_file` names it",
                token_path.display()
            )
        })?
        .trim()
        .to_string();
    if token.is_empty() {
        return Err(format!(
            "the token file {} is empty — it holds the render service's bearer token",
            token_path.display()
        ));
    }
    let (ep, path) = split_url(&req.url)?;
    let body = serde_json::json!({
        "source": req.source,
        "theme": req.theme,
        "width": req.width,
        "format": "png",
    })
    .to_string();
    let auth = format!("Bearer {token}");
    let headers = [
        ("Content-Type", "application/json"),
        ("Accept", "image/png"),
        ("Authorization", auth.as_str()),
    ];
    let resp = letibot_http::send(
        &ep,
        letibot_http::Request {
            method: "POST",
            path: &path,
            headers: &headers,
            body: Some(&body),
        },
    )
    .map_err(|e| match e {
        letibot_http::HttpError::Status { code, body, .. } => http_refusal(code, &body),
        letibot_http::HttpError::Io(io) => {
            let s = io.to_string();
            if s.contains("timed out") || s.contains("WouldBlock") || s.contains("Interrupted") {
                "the renderer timed out".to_string()
            } else if s.contains("refused") {
                "the renderer is not reachable".to_string()
            } else {
                format!("the renderer did not answer: {s}")
            }
        }
        letibot_http::HttpError::Malformed(m) => {
            format!("the renderer's answer was not HTTP: {m}")
        }
    })?;
    let mut png = Vec::new();
    resp.read_to_writer(&mut png)
        .map_err(|e| format!("the renderer's picture did not arrive: {e}"))?;
    if !is_png(&png) {
        return Err("the renderer answered with bytes that are not a PNG".to_string());
    }
    Ok(png)
}

/// One worker's whole job: the disk cache first, then the reader, then the cache written with what
/// came back. A hit costs no request, which is the point of the cache.
fn run_render(req: &MermaidRequest, reader: &MermaidReader) -> Result<Vec<u8>, String> {
    if let Some(bytes) = read_cache(&req.cache_dir, &req.cache_key) {
        return Ok(bytes);
    }
    let bytes = reader(req)?;
    if !is_png(&bytes) {
        return Err("the renderer answered with bytes that are not a PNG".to_string());
    }
    write_cache(&req.cache_dir, &req.cache_key, &bytes);
    Ok(bytes)
}

impl MermaidCards {
    /// The `[render]` table, as the head's own config layer resolved it.
    pub(crate) fn set_config(&mut self, keys: &leticode_config::RenderKeys) {
        self.config = Config::of(keys);
    }

    pub(crate) fn config_state(&self) -> &Config {
        &self.config
    }

    pub(crate) fn held(&self, item_id: &str, index: usize) -> Option<&Held> {
        match self.cards.get(&(item_id.to_string(), index)) {
            Some(State::Held(h)) => Some(h),
            _ => None,
        }
    }

    /// A tool row's draw.io file text, once the scan read it.
    pub(crate) fn file_source(&self, item_id: &str) -> Option<&str> {
        self.file_sources.get(item_id).map(String::as_str)
    }

    /// Cards showing, or asked to show, a marked picture: `(key, kind, plain source)`.
    pub(crate) fn marked_cards(&self) -> Vec<(MermaidKey, Kind, String)> {
        self.marked
            .iter()
            .filter_map(|k| {
                self.base
                    .get(k)
                    .map(|(kind, src)| (k.clone(), *kind, src.clone()))
            })
            .collect()
    }

    /// The source a card's plain picture was drawn from.
    pub(crate) fn base(&self, key: &MermaidKey) -> Option<&(Kind, String)> {
        self.base.get(key)
    }

    /// How far the scan has read: rows past it have no card state yet.
    pub(crate) fn scanned(&self) -> usize {
        self.scanned
    }

    /// A tool row's draw.io file: its name and page count, once the scan found it.
    pub(crate) fn file(&self, item_id: &str) -> Option<(&str, usize)> {
        self.files.get(item_id).map(|(n, p)| (n.as_str(), *p))
    }

    pub(crate) fn failed(&self, item_id: &str, index: usize) -> Option<&str> {
        match self.cards.get(&(item_id.to_string(), index)) {
            Some(State::Failed(why)) => Some(why),
            _ => None,
        }
    }

    /// The pixels of the picture held under an image id, when a card is drawing it: a resize
    /// places it again in the card's own box (`ui::transcript::mermaid::card`), not rano's wider
    /// one, or the terminal's image and the rows it fills would be two different shapes.
    pub(crate) fn picture_px(&self, id: u32) -> Option<(u32, u32)> {
        self.cards.values().find_map(|s| match s {
            State::Held(h) if h.id == id => Some(h.px),
            _ => None,
        })
    }

    /// Whether any card still draws the picture under `id`: one download of the same diagram in
    /// two replies is two cards and one image, and neither may free the other's bytes.
    pub(crate) fn holds_image(&self, id: u32) -> bool {
        self.picture_px(id).is_some()
    }

    /// Record where a draw put a picture card. Called by the drawing side, which is handed a `&`.
    pub(crate) fn place(&self, item_id: &str, index: usize, at: Where) {
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.insert((item_id.to_string(), index), at);
        }
    }

    /// Forget the cards whose rows left the transcript - the rule `PdfCards::retain_rows` keeps.
    pub(crate) fn retain_rows(&mut self, held: &std::collections::HashSet<String>) {
        self.cards.retain(|(id, _), _| held.contains(id));
        self.files.retain(|id, _| held.contains(id));
        self.file_sources.retain(|id, _| held.contains(id));
        self.base.retain(|(id, _), _| held.contains(id));
        self.asked.retain(|(id, _), _| held.contains(id));
        self.marked.retain(|(id, _)| held.contains(id));
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.retain(|(id, _), _| held.contains(id));
        }
    }
}

impl App {
    /// Apply `[render]` from the config layer: a change redraws the conversation, because a
    /// fence's drawn row is its fallback reason as well as its source.
    pub(crate) fn set_render_config(&mut self, keys: &leticode_config::RenderKeys) {
        let next = Config::of(keys);
        if *self.mermaid.config_state() == next {
            return;
        }
        self.mermaid.set_config(keys);
        self.invalidate_history();
    }

    /// Is a render in flight or queued? The loop must keep ticking while one is: the picture is
    /// swapped in on the frame that collects the answer, and nothing else wakes the head for it.
    pub(crate) fn mermaid_busy(&self) -> bool {
        self.mermaid.job.is_some() || !self.mermaid.pending.is_empty()
    }

    /// Collect a finished render, ask for the next fence on the screen, and re-ask when the width,
    /// theme, protocol or renderer moved. Called from the clock: a render is never started by a
    /// frame.
    pub(crate) fn pump_mermaid(&mut self) {
        let fp = (
            self.cfg.width,
            self.cfg.light,
            self.cfg.images,
            self.mermaid.config.clone(),
        );
        if self.mermaid.fingerprint.as_ref() != Some(&fp) {
            self.mermaid.fingerprint = Some(fp);
            self.mermaid.generation += 1;
            self.mermaid.cards.clear();
            self.mermaid.files.clear();
            self.mermaid.file_sources.clear();
            self.mermaid.base.clear();
            self.mermaid.asked.clear();
            self.mermaid.marked.clear();
            self.mermaid.pending.clear();
            self.mermaid.job = None;
            self.mermaid.scanned = 0;
            if let Ok(mut drawn) = self.mermaid.drawn.try_borrow_mut() {
                drawn.clear();
            }
            // No history invalidation here: a width, theme, protocol or config change already
            // invalidated the rows that drew the old answer (body_window, `set_proto`, Background,
            // `set_render_config`). A tick that invalidated on its own would throw away rows
            // between two frames, and a key sliding the view would see a history that vanished
            // under it.
        }
        // A render past its deadline is a wedged browser, not a slow diagram: say so and let the
        // worker's answer, if it ever comes, be dropped by the generation check.
        if let Some(job) = self.mermaid.job.as_ref()
            && self.now_ms.saturating_sub(job.started_ms) >= TIMEOUT_MS
        {
            let job = self.mermaid.job.take().expect("checked");
            self.mermaid_give_up(
                job.key,
                job.lr || job.variant,
                "the renderer timed out".to_string(),
            );
        }
        if let Some(job) = self.mermaid.job.take() {
            match job.rx.try_recv() {
                Ok(res) => {
                    if job.generation == self.mermaid.generation {
                        self.mermaid_land(
                            job.key,
                            job.cache_key,
                            job.source,
                            job.lr || job.variant,
                            job.variant,
                            res,
                        );
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.mermaid.job = Some(job),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if job.generation == self.mermaid.generation {
                        self.mermaid_give_up(
                            job.key,
                            job.lr || job.variant,
                            "the renderer stopped".to_string(),
                        );
                    }
                }
            }
        }
        self.scan_mermaid();
        self.start_mermaid_render();
    }

    /// Walk the rows whose content has not been looked at yet and ask for a render for every
    /// closed mermaid fence that has neither a picture nor a pending request. A disk cache hit is
    /// taken here, without a thread, because it is a file read on the clock and not a frame.
    fn scan_mermaid(&mut self) {
        if self.mermaid.scanned > self.items.len() {
            self.mermaid.scanned = 0;
        }
        // A terminal with no pictures has nothing to swap a card in for: the fence stays source
        // with its reason and no render is asked for. `cfg.images` is in the fingerprint, so
        // turning pictures on re-scans from the top.
        if !self.cfg.images {
            self.mermaid.scanned = self.items.len();
            return;
        }
        let start = self.mermaid.scanned;
        let mut scanned = start;
        let mut found: Vec<(MermaidKey, Kind, String)> = Vec::new();
        let mut files: Vec<(MermaidKey, String, FileFound)> = Vec::new();
        for (at, it) in self.items.iter().enumerate().skip(start) {
            // A row whose body has not arrived stops the walk and is looked at next tick: a mark
            // moved past an announced row would never come back for the diagram in it.
            let Some(item) = it.item.as_ref() else { break };
            scanned += 1;
            if let letibot_transcript::TranscriptItem::ToolResult { name, call_id, .. } = item {
                let key = (it.item_id.clone(), 0);
                if !is_file_tool(name) || self.mermaid.cards.contains_key(&key) {
                    continue;
                }
                let Some(path) = self.call_path(at, call_id) else {
                    continue;
                };
                if !crate::app::drawio::is_drawio_path(&path) {
                    continue;
                }
                let full = self.media_path(&path);
                if !full.is_file() {
                    continue;
                }
                let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                files.push((key, name, read_drawio_file(&full)));
                continue;
            }
            let letibot_transcript::TranscriptItem::Assistant { text, .. } = item else {
                continue;
            };
            if !text.contains("```") && !text.contains("~~~") {
                continue;
            }
            for fence in crate::ui::transcript::mermaid::fences(text) {
                if !fence.closed {
                    continue;
                }
                let source = fence.source();
                if source.trim().is_empty() {
                    continue;
                }
                let key = (it.item_id.clone(), fence.index);
                if self.mermaid.cards.contains_key(&key) {
                    continue;
                }
                if fence.kind == Kind::Mermaid && !matches!(self.mermaid.config, Config::On { .. })
                {
                    continue;
                }
                found.push((key, fence.kind, source));
            }
        }
        self.mermaid.scanned = scanned;
        let theme = theme_of(self.cfg.light).to_string();
        let width = width_px(self.cfg.width);
        for (key, name, file) in files {
            let source = match file {
                FileFound::Text(t) => t,
                FileFound::Png(bytes) => {
                    self.mermaid.files.insert(key.0.clone(), (name, 1));
                    let ck = bytes_key(&bytes);
                    self.mermaid_land_cached(key, ck, String::new(), bytes);
                    continue;
                }
                FileFound::Failed(why) => {
                    self.mermaid.files.insert(key.0.clone(), (name, 1));
                    self.mermaid_failed(key, why);
                    continue;
                }
            };
            let pages = crate::app::drawio::page_count(&source);
            self.mermaid.files.insert(key.0.clone(), (name, pages));
            self.mermaid
                .file_sources
                .insert(key.0.clone(), source.clone());
            found.push((key, Kind::Drawio, source));
        }
        let cache_dir = self.mermaid.cache_dir.clone();
        for (key, kind, source) in found {
            let ck = cache_key_of(kind, &source, &theme, width);
            if let Some(bytes) = read_cache(&cache_dir, &ck) {
                self.mermaid_land_cached(key, ck, source, bytes);
                continue;
            }
            let (url, token_file) = match (kind, self.mermaid.config.clone()) {
                (Kind::Drawio, _) => (String::new(), String::new()),
                (Kind::Mermaid, Config::On { url, token_file }) => (url, token_file),
                _ => continue,
            };
            self.mermaid.cards.insert(key.clone(), State::Pending);
            self.mermaid.pending.push_back(Task {
                key,
                req: MermaidRequest {
                    kind,
                    source,
                    theme: theme.clone(),
                    width,
                    url,
                    token_file,
                    cache_key: ck,
                    cache_dir: cache_dir.clone(),
                    marks: None,
                },
                lr: false,
                variant: false,
            });
        }
    }

    /// The path a file tool's call named, read off the reply that made the call: the nearest
    /// assistant row before the result that carries `call_id`.
    fn call_path(&self, at: usize, call_id: &str) -> Option<String> {
        self.items[..at].iter().rev().take(256).find_map(|it| {
            let letibot_transcript::TranscriptItem::Assistant { tool_calls, .. } =
                it.item.as_ref()?
            else {
                return None;
            };
            tool_calls
                .iter()
                .find(|c| c.id == call_id)
                .and_then(|c| file_tool_path(&c.arguments))
        })
    }

    /// Start the next queued render on a thread of its own, unless one is still in flight.
    fn start_mermaid_render(&mut self) {
        if self.mermaid.job.is_some() {
            return;
        }
        let Some(task) = self.mermaid.pending.pop_front() else {
            return;
        };
        let reader: MermaidReader = match task.req.kind {
            Kind::Mermaid => self
                .mermaid
                .reader
                .clone()
                .unwrap_or_else(|| Arc::new(render_http)),
            Kind::Drawio => self
                .mermaid
                .drawio_reader
                .clone()
                .unwrap_or_else(|| Arc::new(render_drawio)),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let req = task.req.clone();
        let cache_key = task.req.cache_key.clone();
        let source = task.req.source.clone();
        let spawned = std::thread::Builder::new()
            .name("mermaid-render".into())
            .spawn(move || {
                let _ = tx.send(run_render(&req, &reader));
            });
        match spawned {
            Ok(_) => {
                self.mermaid.job = Some(Job {
                    key: task.key,
                    cache_key,
                    source,
                    lr: task.lr,
                    variant: task.variant,
                    generation: self.mermaid.generation,
                    started_ms: self.now_ms,
                    rx,
                });
            }
            Err(_) => {
                self.mermaid_give_up(
                    task.key,
                    task.lr || task.variant,
                    "no thread could be started to render it".to_string(),
                );
            }
        }
    }

    /// A cache hit: the picture is already on disk, so it is uploaded and drawn without a request.
    fn mermaid_land_cached(
        &mut self,
        key: MermaidKey,
        cache_key: String,
        source: String,
        bytes: Vec<u8>,
    ) {
        self.mermaid_store(key, cache_key, source, false, false, bytes);
    }

    fn mermaid_land(
        &mut self,
        key: MermaidKey,
        cache_key: String,
        source: String,
        lr: bool,
        variant: bool,
        res: Result<Vec<u8>, String>,
    ) {
        match res {
            Ok(bytes) => self.mermaid_store(key, cache_key, source, lr, variant, bytes),
            Err(why) => self.mermaid_give_up(key, lr, why),
        }
    }

    /// Store a picture for a fence, hand its bytes to the terminal once, and redraw the row.
    fn mermaid_store(
        &mut self,
        key: MermaidKey,
        cache_key: String,
        source: String,
        lr: bool,
        variant: bool,
        bytes: Vec<u8>,
    ) {
        if !is_png(&bytes) {
            self.mermaid_give_up(
                key,
                lr,
                "the renderer answered with bytes that are not a PNG".into(),
            );
            return;
        }
        let (w, h) = crate::ui::render::picture_size(&bytes);
        let (Some(pw), Some(ph)) = (w, h) else {
            self.mermaid_give_up(key, lr, "the renderer's PNG carried no size".to_string());
            return;
        };
        let base64: Arc<str> = Arc::from(letibot_transcript::media::encode_base64(&bytes));
        let id = rano::term::graphics::image_id(&format!("mermaid:{cache_key}"));
        let held = Held {
            id,
            px: (pw, ph),
            png: base64.clone(),
            ck: cache_key.clone(),
        };
        if !variant && !source.is_empty() {
            let kind = self
                .mermaid
                .base
                .get(&key)
                .map(|(k, _)| *k)
                .unwrap_or_else(|| self.diagram_kind_of(&key));
            self.mermaid
                .base
                .insert(key.clone(), (kind, source.clone()));
        }
        let before = self.mermaid.cards.insert(key.clone(), State::Held(held));
        // The picture this one replaces - the tall first render an LR redraw supersedes - is no
        // longer drawn by any card: its bytes go, or the terminal holds them for nothing.
        if let Some(State::Held(old)) = before
            && old.id != id
            && !self.mermaid.holds_image(old.id)
            && self.images_sent.remove(&old.id).is_some()
        {
            self.image_uploads
                .push(self.wrap_picture(&rano::term::graphics::image_delete(old.id)));
        }
        self.upload_mermaid_picture(id, &base64, (pw, ph));
        self.invalidate_history();
        if !lr && !variant {
            self.mermaid_ask_lr(key, &source, (pw, ph));
        }
    }

    /// A diagram drawn a card wide and tall as a strip is asked for left to right, when its header
    /// says a top-down flowchart. The first render's shape is the fact that decides: a wide drawing
    /// is left alone, and the LR redraw itself is never asked to turn again.
    fn mermaid_ask_lr(&mut self, key: MermaidKey, source: &str, px: (u32, u32)) {
        if px.0 as u64 * 2 >= px.1 as u64 {
            return;
        }
        let Some(lr) = swap_tall_source(source) else {
            return;
        };
        let Config::On { url, token_file } = self.mermaid.config.clone() else {
            return;
        };
        let theme = theme_of(self.cfg.light).to_string();
        let width = width_px(self.cfg.width);
        let ck = cache_key(&lr, &theme, width);
        if let Some(bytes) = read_cache(&self.mermaid.cache_dir, &ck) {
            self.mermaid_store(key, ck, lr, true, false, bytes);
            return;
        }
        self.mermaid.pending.push_back(Task {
            key,
            req: MermaidRequest {
                kind: Kind::Mermaid,
                source: lr,
                theme,
                width,
                url,
                token_file,
                cache_key: ck,
                cache_dir: self.mermaid.cache_dir.clone(),
                marks: None,
            },
            lr: true,
            variant: false,
        });
    }

    /// Show `source` on a card, with draw.io `marks` when given: a cached picture at once, else a
    /// render on the clock. A failure leaves the picture already shown; it is never the base.
    pub(crate) fn mermaid_variant(
        &mut self,
        key: MermaidKey,
        kind: Kind,
        source: String,
        marks: Option<crate::app::drawio::Marks>,
    ) {
        let theme = theme_of(self.cfg.light).to_string();
        let width = width_px(self.cfg.width);
        let ck = match &marks {
            Some(m) => cache_key_of(kind, &format!("{source}\0marks:{m:?}"), &theme, width),
            None => cache_key_of(kind, &source, &theme, width),
        };
        let plain = marks.is_none()
            && self
                .mermaid
                .base
                .get(&key)
                .is_some_and(|(_, b)| *b == source);
        if !plain {
            self.mermaid.marked.insert(key.clone());
        }
        if self.mermaid.held(&key.0, key.1).is_some_and(|h| h.ck == ck) {
            self.mermaid.asked.remove(&key);
            if plain {
                self.mermaid.marked.remove(&key);
            }
            return;
        }
        if self.mermaid.asked.get(&key) == Some(&ck) {
            return;
        }
        let (url, token_file) = match (kind, self.mermaid.config.clone()) {
            (Kind::Drawio, _) => (String::new(), String::new()),
            (Kind::Mermaid, Config::On { url, token_file }) => (url, token_file),
            _ => return,
        };
        self.mermaid.asked.insert(key.clone(), ck.clone());
        self.mermaid
            .pending
            .retain(|t| !(t.variant && t.key == key));
        if let Some(bytes) = read_cache(&self.mermaid.cache_dir, &ck) {
            self.mermaid_store(key, ck, source, true, true, bytes);
            return;
        }
        self.mermaid.pending.push_back(Task {
            key,
            req: MermaidRequest {
                kind,
                source,
                theme,
                width,
                url,
                token_file,
                cache_key: ck,
                cache_dir: self.mermaid.cache_dir.clone(),
                marks,
            },
            lr: true,
            variant: true,
        });
    }

    /// Why no picture is shown for a fence. A redraw that failed is not one: the picture already
    /// on the card is the diagram, drawn the way it was drawn.
    fn mermaid_give_up(&mut self, key: MermaidKey, lr: bool, why: String) {
        if lr {
            return;
        }
        self.mermaid_failed(key, why);
    }

    fn mermaid_failed(&mut self, key: MermaidKey, why: String) {
        self.mermaid.cards.insert(key.clone(), State::Failed(why));
        if let Ok(mut drawn) = self.mermaid.drawn.try_borrow_mut() {
            drawn.remove(&key);
        }
        self.invalidate_history();
    }

    /// Upload a mermaid picture once, under the id its placeholder rows name, and place it at the
    /// box those rows use. Same two kitty commands every inline picture goes through; a picture
    /// taller than the card's rows is placed with the source rectangle the card shows.
    fn upload_mermaid_picture(&mut self, id: u32, base64: &str, px: (u32, u32)) {
        if self.images_sent.contains_key(&id) {
            return;
        }
        self.images_sent.insert(id, (Some(px.0), Some(px.1)));
        let upload = rano::term::graphics::image_upload(id, base64);
        self.image_uploads.push(self.wrap_picture(&upload));
        let place = self.mermaid_card_place(id, px);
        self.image_uploads.push(place);
    }

    /// The wrapped placement of a card picture at this frame's width: what the upload, a resize
    /// and the viewer closing all put the terminal back to.
    pub(crate) fn mermaid_card_place(&self, id: u32, px: (u32, u32)) -> Vec<u8> {
        let width = crate::ui::transcript::mermaid::card_width(self.cfg.width);
        let card = crate::ui::transcript::mermaid::card(px, width);
        self.wrap_picture(&crate::ui::transcript::mermaid::place(id, card))
    }

    /// The rows of the mermaid picture cards on this window, as `(row of the window, key)`: the
    /// sibling of `document_rows_in`, read off the same spans and the draw's own `drawn` record.
    pub(crate) fn mermaid_rows_in(&self, start: usize, end: usize) -> Vec<(usize, MermaidKey)> {
        let end = end.min(self.hist_lines.len());
        let Ok(drawn) = self.mermaid.drawn.try_borrow() else {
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

    /// A click on a diagram card, or Enter over the newest one: the picture whole, in the viewer
    /// that scrolls a diagram taller than the pane - or, while no picture has landed, the raw
    /// source in the popup it used to open. A tool row's draw.io file has no fence: only its
    /// picture opens.
    pub(crate) fn open_mermaid(&mut self, item_id: &str, index: usize) {
        let Some(item) = self.items.iter().find(|i| i.item_id == item_id) else {
            return;
        };
        let fence = match item.item.as_ref() {
            Some(letibot_transcript::TranscriptItem::Assistant { text, .. }) => {
                crate::ui::transcript::mermaid::fences(text)
                    .into_iter()
                    .nth(index)
            }
            _ => None,
        };
        let source = fence.as_ref().map(|f| f.source());
        if let Some(held) = self.mermaid.held(item_id, index) {
            let (id, px, png) = (held.id, held.px, held.png.to_string());
            let pad = png.ends_with("==") as usize + png.ends_with('=') as usize;
            let bytes = (png.len() / 4) * 3 - pad.min(2);
            self.open_popup(crate::app::diff_popup::PopupBody::Picture {
                id,
                png,
                media_type: "image/png".to_string(),
                px: (Some(px.0), Some(px.1)),
                bytes,
                source,
                whole: true,
            });
            // The terminal already holds the bytes at the card's box: the viewer's first frame
            // places them at the pane's, so the book starts at the card's.
            let width = crate::ui::transcript::mermaid::card_width(self.cfg.width);
            let card = crate::ui::transcript::mermaid::card(px, width);
            if self.images_sent.contains_key(&id) {
                self.pictures.adopt(id, (card.cols, card.rows));
            }
            return;
        }
        let (Some(fence), Some(source)) = (fence, source) else {
            return;
        };
        let lines = source.lines().count();
        self.open_text_popup(
            source,
            (
                format!(
                    "{} · {lines} line{}",
                    fence.kind.label(),
                    if lines == 1 { "" } else { "s" }
                ),
                rano::style::Role::Strong,
            ),
        );
    }

    /// The newest mermaid card the last frame drew, by the row it is on - what Enter opens where
    /// a click has a position and a key has none.
    pub(crate) fn newest_mermaid_ref(&self) -> Option<MermaidKey> {
        self.mermaid_rows
            .iter()
            .max_by_key(|(y, _)| *y)
            .and_then(|(_, k)| self.mermaid_refs.get(*k).cloned())
    }
}
