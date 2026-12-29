//! A row's reference to bytes kept outside it, in the box's blob store. One shape for a text spill,
//! an image, a video or a file: the row carries this and a line of text, never the bytes.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::media::{Media, encode_base64};
use crate::seam::Seam;
use crate::{TranscriptItem, UserPart};

/// Where the bytes of a ref are. Absent means `here`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobState {
    Here,
    Fetching,
    OnHost,
    Gone,
}

/// Who wrote a ref's `alt`, so a model's caption is never read as the producer's own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AltBy {
    Producer,
    Summary,
    Model,
}

/// The host a blob is still on. Never its path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BlobOrigin {
    pub host: String,
}

/// One blob a row references. `id`, `kind`, `mime` and `bytes` are always present; the rest is
/// absent when unknown, and absent is not zero.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BlobRef {
    /// The full SHA-256 of the bytes, 64 lowercase hex.
    pub id: String,
    /// `text|image|document|video|audio|model|file`.
    pub kind: String,
    pub mime: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::tolerant::blob_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub state: Option<BlobState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<BlobOrigin>,
    /// What the bytes are, in words: what a model reads instead of them and what survives a fold.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alt: String,
    #[serde(
        default,
        deserialize_with = "crate::tolerant::alt_by",
        skip_serializing_if = "Option::is_none"
    )]
    pub alt_by: Option<AltBy>,
}

/// Past this an alt is cut: it rides every prompt that carries its row.
pub const ALT_MAX: usize = 300;

/// Whether `s` is a full blob id.
pub fn is_blob_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `s` is a spill hash written before the blob store: the first 16 hex of the same SHA-256.
pub fn is_legacy_spill_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl BlobRef {
    /// A text spill's ref, its alt the deterministic summary of the whole output.
    pub fn text(id: &str, tool: &str, full: &str) -> BlobRef {
        BlobRef {
            id: id.to_string(),
            kind: "text".into(),
            mime: "text/plain".into(),
            bytes: full.len() as u64,
            name: None,
            width: None,
            height: None,
            duration_ms: None,
            poster: None,
            state: None,
            origin: None,
            alt: text_alt(tool, full),
            alt_by: Some(AltBy::Summary),
        }
    }
}

impl BlobRef {
    /// A picture's or a document's ref, beside the [`Media`] that names the same id.
    pub fn media(id: &str, tool: &str, m: &Media) -> BlobRef {
        BlobRef {
            id: id.to_string(),
            kind: if m.is_document() { "document" } else { "image" }.into(),
            mime: m.mime.clone(),
            bytes: m.bytes as u64,
            name: None,
            width: m.width,
            height: m.height,
            duration_ms: None,
            poster: None,
            state: None,
            origin: None,
            alt: clean_alt(&format!("`{tool}` read {}", m.summary())),
            alt_by: Some(AltBy::Summary),
        }
    }
}

/// What a prompt part's `data_ref` says when its bytes are in the store: `blob:<id>`, the spelling
/// a room message already uses for the same ids.
pub const DATA_REF_PREFIX: &str = "blob:";

pub fn data_ref_of(id: &str) -> String {
    format!("{DATA_REF_PREFIX}{id}")
}

/// The blob a `data_ref` names, or `None` for inline bytes.
pub fn data_ref_blob(data_ref: &str) -> Option<&str> {
    data_ref
        .strip_prefix(DATA_REF_PREFIX)
        .filter(|id| is_blob_id(id))
}

static ROOTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A store this process reads blobs from, besides the box's own under the data dir. A daemon whose
/// store is elsewhere (a test, `--spill-dir`) registers it. Several roots are safe together: an id
/// names the same bytes in each.
pub fn register_root(root: impl Into<PathBuf>) {
    let root = root.into();
    let mut roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
    if !roots.contains(&root) {
        roots.push(root);
    }
}

fn roots() -> Vec<PathBuf> {
    let mut out = ROOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(d) = letibot_paths::data_dir() {
        out.push(d.join(letibot_blob::DIR));
    }
    out
}

/// The file holding blob `id` on this box, if any store here holds it.
pub fn path_of(id: &str) -> Option<PathBuf> {
    if !is_blob_id(id) {
        return None;
    }
    roots()
        .into_iter()
        .map(|r| letibot_blob::Store::open(r).path(id))
        .find(|p| p.is_file())
}

/// The bytes of blob `id`, up to `cap`; `None` when no store here holds it or it is bigger.
pub fn read(id: &str, cap: u64) -> Option<Vec<u8>> {
    let path = path_of(id)?;
    if std::fs::metadata(&path).ok()?.len() > cap {
        return None;
    }
    std::fs::read(path).ok()
}

/// A blob's bytes as the bare base64 a multimodal request carries.
pub fn base64_of(id: &str) -> Option<String> {
    read(id, u64::MAX).map(|b| encode_base64(&b))
}

/// Put the bytes back on a row that names a blob, for a reader that takes only `data:` references:
/// a request to a provider, or a head older than the blob store. A picture over `cap`, or one no
/// store here holds, stays a reference; the count of those is returned.
pub fn hydrate_item(item: &mut TranscriptItem, cap: u64) -> usize {
    let mut missing = 0;
    let uri = |id: &str, mime: &str| {
        read(id, cap).map(|b| format!("data:{mime};base64,{}", encode_base64(&b)))
    };
    match item {
        TranscriptItem::ToolResult { media: Some(m), .. } if m.data_ref.is_empty() => {
            if let Some(id) = m.blob.as_deref() {
                match uri(id, &m.mime) {
                    Some(d) => m.data_ref = d,
                    None => missing += 1,
                }
            }
        }
        TranscriptItem::User { parts, .. } => {
            for p in parts {
                if let UserPart::Image {
                    media_type,
                    data_ref,
                }
                | UserPart::Document {
                    media_type,
                    data_ref,
                    ..
                } = p
                    && let Some(id) = data_ref_blob(data_ref)
                {
                    match uri(id, media_type) {
                        Some(d) => *data_ref = d,
                        None => missing += 1,
                    }
                }
            }
        }
        _ => {}
    }
    missing
}

/// Whether a row names a blob where an older reader expects bytes.
pub fn names_blob_bytes(item: &TranscriptItem) -> bool {
    match item {
        TranscriptItem::ToolResult { media: Some(m), .. } => {
            m.data_ref.is_empty() && m.blob.is_some()
        }
        TranscriptItem::User { parts, .. } => parts.iter().any(|p| {
            matches!(
                p,
                UserPart::Image { data_ref, .. } | UserPart::Document { data_ref, .. }
                    if data_ref_blob(data_ref).is_some()
            )
        }),
        _ => false,
    }
}

/// The rows with every blob a request carries read back in, or borrowed when none names one.
pub fn hydrated(items: &[TranscriptItem]) -> Cow<'_, [TranscriptItem]> {
    if !items.iter().any(names_blob_bytes) {
        return Cow::Borrowed(items);
    }
    let mut out = items.to_vec();
    for item in out.iter_mut().filter(|i| names_blob_bytes(i)) {
        hydrate_item(item, u64::MAX);
    }
    Cow::Owned(out)
}

/// Every blob id a row names: its refs, a picture's, a poster's, and a prompt part's.
pub fn ids_in(item: &TranscriptItem) -> Vec<&str> {
    let mut out = Vec::new();
    match item {
        TranscriptItem::ToolResult { media, blobs, .. } => {
            out.extend(media.as_ref().and_then(|m| m.blob.as_deref()));
            for b in blobs {
                out.push(b.id.as_str());
                out.extend(b.poster.as_deref());
            }
        }
        TranscriptItem::User { parts, .. } => {
            for p in parts {
                if let UserPart::Image { data_ref, .. } | UserPart::Document { data_ref, .. } = p {
                    out.extend(data_ref_blob(data_ref));
                }
            }
        }
        _ => {}
    }
    out
}

fn clean_alt(s: &str) -> String {
    let mut alt: String = s.chars().filter(|c| !c.is_control()).collect();
    if alt.len() > ALT_MAX {
        let mut cut = ALT_MAX;
        while !alt.is_char_boundary(cut) {
            cut -= 1;
        }
        alt.truncate(cut);
    }
    alt
}

/// `` `grep` output, 412000 lines, 16.5 MB; first line: ... `` - capped and free of control chars.
pub fn text_alt(tool: &str, full: &str) -> String {
    alt_line(tool, Some(full.lines().count()), full.len() as u64, full)
}

fn alt_line(tool: &str, lines: Option<usize>, bytes: u64, text: &str) -> String {
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let first: String = first
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    let lines = lines.map(|n| format!("{n} lines, ")).unwrap_or_default();
    let mut alt = format!(
        "`{tool}` output, {lines}{}; first line: {first}",
        human(bytes)
    );
    if alt.len() > ALT_MAX {
        let mut cut = ALT_MAX;
        while !alt.is_char_boundary(cut) {
            cut -= 1;
        }
        alt.truncate(cut);
    }
    alt
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

/// The blob refs a stored payload's seam lines name, newest spelling or old. A row whose payload
/// was bounded carries exactly one; the size is the head, the middle and the tail together.
pub fn refs_in(tool: &str, payload: &str) -> Vec<BlobRef> {
    let mut out = Vec::new();
    for line in payload.lines() {
        let Some(seam) = Seam::parse(line) else {
            continue;
        };
        if !is_blob_id(&seam.hash) {
            continue;
        }
        let tail = match payload.find(line) {
            Some(at) => payload.len().saturating_sub(at + line.len() + 1),
            None => 0,
        };
        let bytes = (seam.offset + seam.bytes + tail) as u64;
        let mut r = BlobRef::text(&seam.hash, tool, "");
        r.bytes = bytes;
        r.alt = alt_line(tool, None, bytes, payload);
        out.push(r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ref_serialises_only_what_is_known() {
        let r = BlobRef::text(&"a".repeat(64), "grep", "one\ntwo\n");
        let v = serde_json::to_value(&r).unwrap();
        let mut keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["alt", "alt_by", "bytes", "id", "kind", "mime"]);
        assert_eq!(v["alt_by"], "summary");
        assert!(
            r.alt
                .starts_with("`grep` output, 2 lines, 8 bytes; first line: one")
        );
        let back: BlobRef = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn an_alt_is_capped_and_has_no_control_characters() {
        let full = format!("{}\x1b[31m\n", "é".repeat(400));
        let alt = text_alt("bash", &full);
        assert!(alt.len() <= ALT_MAX);
        assert!(!alt.chars().any(char::is_control));
    }

    fn picture_row(id: &str) -> (TranscriptItem, Vec<u8>) {
        let png = crate::testing::png(4, 3);
        let mut m = Media::of("a.png", &png).unwrap();
        m.data_ref = String::new();
        m.blob = Some(id.to_string());
        let item = TranscriptItem::ToolResult {
            call_id: "c".into(),
            name: "read".into(),
            outcome: crate::ToolOutcome::Ok,
            payload: String::new(),
            edits: Vec::new(),
            origin: None,
            media: Some(m),
            blobs: Vec::new(),
            ran_ms: None,
            decision: None,
        };
        (item, png)
    }

    /// The row holds an id; the request that carries it holds the picture.
    #[test]
    fn a_request_reads_a_blob_picture_back_and_the_row_stays_a_reference() {
        let dir = std::env::temp_dir().join(format!("blob-hydrate-{}", std::process::id()));
        let png = crate::testing::png(4, 3);
        let id = letibot_blob::Store::open(&dir)
            .put(&png, Default::default())
            .unwrap()
            .id;
        register_root(&dir);
        let (row, _) = picture_row(&id);
        let user = TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![UserPart::Image {
                media_type: "image/png".into(),
                data_ref: data_ref_of(&id),
            }],
        };
        let items = vec![row.clone(), user];
        let wire = crate::media::media_in_order(&items);
        assert_eq!(wire, vec![encode_base64(&png); 2]);
        let Cow::Owned(sent) = hydrated(&items) else {
            panic!("a blob row is read back, not borrowed");
        };
        assert!(!sent.iter().any(names_blob_bytes));
        assert_eq!(ids_in(&items[0]), vec![id.as_str()]);
        assert_eq!(ids_in(&items[1]), vec![id.as_str()]);
        assert!(names_blob_bytes(&items[0]), "the row itself is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A picture no store here holds stays a reference and is counted, not sent as nothing.
    #[test]
    fn a_blob_not_here_stays_a_reference() {
        let (mut row, _) = picture_row(&"d".repeat(64));
        assert_eq!(hydrate_item(&mut row, u64::MAX), 1);
        assert!(names_blob_bytes(&row));
    }

    #[test]
    fn a_bounded_payload_names_its_blob() {
        let id = "b".repeat(64);
        let seam = Seam {
            bytes: 1000,
            lines: 10,
            hash: id.clone(),
            offset: 6,
        };
        let payload = format!("head\n\n{}\ntail\n", seam.render());
        let refs = refs_in("bash", &payload);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].id, id);
        assert_eq!(refs[0].bytes, 6 + 1000 + 5);
        // A legacy 16-hex hash is no blob id, so it names no ref.
        let old = payload.replace(&id, "0123456789abcdef");
        assert!(refs_in("bash", &old).is_empty());
    }
}
