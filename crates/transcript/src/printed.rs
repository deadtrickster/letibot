//! Pictures a command printed as base64: read back as the picture, so the text never stands in a
//! row. A whole picture becomes the row's media; one whose bytes were cut keeps its label alone.

use crate::TranscriptItem;
use crate::media::{Media, complete_image, decode_base64, encode_base64, picture_size, sniff_mime};
use crate::seam::Seam;

/// The base64 of each supported picture's first bytes: a payload with none of them is not walked.
const LEADS: [&str; 4] = ["iVBORw0KGgo", "/9j/", "R0lGOD", "UklGR"];

/// Fewer characters than this that do not make a whole picture are left as text.
const SHORTEST: usize = 64;

/// A payload with its printed pictures read: the label stands where the base64 stood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Printed {
    pub payload: String,
    /// The first picture that is whole. A row carries one.
    pub media: Option<Media>,
}

/// The pictures in a payload, or `None` when no line of it is one.
pub fn pictures(payload: &str) -> Option<Printed> {
    if !LEADS.iter().any(|l| payload.contains(l)) {
        return None;
    }
    let lines: Vec<&str> = payload.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut media = None;
    let mut found = false;
    let mut at = 0;
    while at < lines.len() {
        match picture_at(&lines, at) {
            Some((next, label, picture)) => {
                found = true;
                out.push(label);
                media = media.or(picture);
                at = next;
            }
            None => {
                out.push(lines[at].to_string());
                at += 1;
            }
        }
    }
    found.then(|| Printed {
        payload: out.join("\n"),
        media,
    })
}

/// A tool result with its printed pictures read. A row that already carries a picture keeps it.
pub fn read_pictures(item: &mut TranscriptItem) {
    if let TranscriptItem::ToolResult { payload, media, .. } = item
        && let Some(read) = pictures(payload)
    {
        *payload = read.payload;
        if media.is_none() {
            *media = read.media;
        }
    }
}

/// `PNG 660×155 · 41 KB`, the line a picture is called by where it is not drawn.
pub fn label(mime: &str, size: (Option<u32>, Option<u32>), bytes: usize) -> String {
    let kind = mime.trim_start_matches("image/").to_ascii_uppercase();
    let size = match size {
        (Some(w), Some(h)) => format!(" {w}×{h}"),
        _ => String::new(),
    };
    const K: usize = 1024;
    let weight = match bytes {
        b if b >= K * K => format!("{:.1} MB", b as f64 / (K * K) as f64),
        b if b >= K => format!("{} KB", b / K),
        b => format!("{b} B"),
    };
    format!("{kind}{size} · {weight}")
}

/// The picture that starts on line `at`: the line after it, its label, and its bytes when whole.
fn picture_at(lines: &[&str], at: usize) -> Option<(usize, String, Option<Media>)> {
    let first = lines[at].trim();
    let first = match first.strip_prefix("data:image/") {
        Some(rest) => rest.split_once(";base64,")?.1,
        None => first,
    };
    if !is_base64(first) {
        return None;
    }
    let mime = picture_mime(&decode_base64(&first[..first.len().min(SHORTEST)]))?;
    let mut text = first.to_string();
    let mut next = at + 1;
    let mut missing = 0;
    let mut bytes = decode_base64(&text);
    if !complete_image(mime, &bytes) {
        // An encoder wraps at one width and ends on a shorter line.
        let mut full = !first.ends_with('=');
        while let Some(line) = lines.get(next).map(|l| l.trim()) {
            if let Some(n) = omitted(line) {
                missing += n;
                next += 1;
                if let Some(tail) = lines.get(next).map(|l| l.trim()).filter(|l| is_base64(l)) {
                    text.push_str(tail);
                    next += 1;
                    full = !tail.ends_with('=');
                }
            } else if full && is_base64(line) && line.len() <= first.len() {
                text.push_str(line);
                next += 1;
                full = line.len() == first.len() && !line.ends_with('=');
            } else {
                break;
            }
        }
        if missing == 0 && next > at + 1 {
            bytes = decode_base64(&text);
        }
    }
    let size = picture_size(mime, &bytes);
    if missing == 0 && complete_image(mime, &bytes) {
        let picture = Media {
            mime: mime.to_string(),
            bytes: bytes.len(),
            width: size.0,
            height: size.1,
            data_ref: format!("data:{mime};base64,{}", encode_base64(&bytes)),
            blob: None,
            delivered: false,
        };
        return Some((next, label(mime, size, bytes.len()), Some(picture)));
    }
    if text.len() < SHORTEST {
        return None;
    }
    let weight = (text.len() + missing) / 4 * 3;
    let label = format!("{} · cut in the output", label(mime, size, weight));
    Some((next, label, None))
}

fn is_base64(line: &str) -> bool {
    let body = line.trim_end_matches('=');
    !body.is_empty()
        && line.len() - body.len() <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

/// The type the first bytes name. A PNG's first chunk has to be its header: eight bytes of
/// signature alone say nothing about a size.
fn picture_mime(head: &[u8]) -> Option<&'static str> {
    let mime = sniff_mime("", head)?;
    (mime.starts_with("image/") && (mime != "image/png" || head.get(12..16) == Some(b"IHDR")))
        .then_some(mime)
}

/// How many bytes a line says were left out: this crate's seam, or Codex's own sentence.
fn omitted(line: &str) -> Option<usize> {
    if let Some(seam) = Seam::parse(line) {
        return Some(seam.bytes);
    }
    line.strip_prefix("... ")?
        .strip_suffix(" bytes omitted ...")?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{jpeg, png, png_header_only};

    fn read(payload: &str) -> Printed {
        pictures(payload).unwrap_or_else(|| panic!("no picture read in {} bytes", payload.len()))
    }

    #[test]
    fn a_picture_on_a_line_of_its_own_is_the_rows_media() {
        let bytes = png(66, 15);
        let b64 = encode_base64(&bytes);
        for (payload, want) in [
            (format!("{b64}\n"), "PNG 66×15 · 3 KB\n".to_string()),
            (
                format!("before\ndata:image/png;base64,{b64}\nafter"),
                "before\nPNG 66×15 · 3 KB\nafter".to_string(),
            ),
        ] {
            let got = read(&payload);
            assert_eq!(got.payload, want);
            let m = got.media.expect("the picture");
            assert_eq!((m.width, m.height), (Some(66), Some(15)));
            assert_eq!(decode_base64(m.wire_base64()), bytes);
        }
    }

    #[test]
    fn a_wrapped_picture_is_one_picture() {
        let bytes = png(66, 15);
        let b64 = encode_base64(&bytes);
        let wrapped: Vec<&str> = b64
            .as_bytes()
            .chunks(76)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        let got = read(&format!("{}\ndone\n", wrapped.join("\n")));
        assert_eq!(got.payload, "PNG 66×15 · 3 KB\ndone\n");
        assert_eq!(decode_base64(got.media.unwrap().wire_base64()), bytes);
    }

    #[test]
    fn a_second_picture_keeps_its_label() {
        let (a, b) = (encode_base64(&png(4, 4)), encode_base64(&jpeg(20, 10)));
        let got = read(&format!("{a}\n{b}"));
        let lines: Vec<&str> = got.payload.lines().collect();
        assert!(lines[0].starts_with("PNG 4×4 · "), "{lines:?}");
        assert!(lines[1].starts_with("JPEG 20×10 · "), "{lines:?}");
        assert_eq!(got.media.unwrap().mime, "image/png");
    }

    /// Codex keeps the two ends of an output over a megabyte, and so does a stored row's seam.
    #[test]
    fn a_picture_cut_in_the_middle_is_named_and_not_shown_as_text() {
        let b64 = encode_base64(&png(400, 400));
        let (head, rest) = b64.split_at(50_000);
        let (gone, tail) = rest.split_at(rest.len() - 50_001);
        let seam = Seam {
            bytes: gone.len(),
            lines: 1,
            hash: "0".repeat(64),
            offset: head.len(),
        }
        .render();
        for cut in [format!("... {} bytes omitted ...", gone.len()), seam] {
            let got = read(&format!("{head}\n{cut}\n{tail}"));
            assert_eq!(got.payload, "PNG 400×400 · 625 KB · cut in the output");
            assert!(got.media.is_none(), "half a picture is not one");
        }
    }

    #[test]
    fn text_is_left_alone() {
        for text in [
            "",
            "iVBORw0KGgo is how a PNG starts",
            "/9j/short",
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5eg==",
        ] {
            assert_eq!(pictures(text), None, "{text:?}");
        }
        // A signature with no header under it is not a picture, however long.
        assert_eq!(pictures(&"iVBORw0KGgoAAAAN".repeat(100)), None);
        // And a header with no picture under it is too short to be worth a label.
        assert_eq!(pictures(&encode_base64(&png_header_only(8, 8))), None);
    }
}
