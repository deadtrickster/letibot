//! A row's reference to bytes kept outside it, in the box's blob store. One shape for a text spill,
//! an image, a video or a file: the row carries this and a line of text, never the bytes.

use crate::seam::Seam;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<BlobState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<BlobOrigin>,
    /// What the bytes are, in words: what a model reads instead of them and what survives a fold.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
