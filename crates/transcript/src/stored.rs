//! What a stored tool result may hold: bounded by BYTES at write, never by lines. One shape, so the
//! write path, the request path and the accounting that judges a window all agree on what a row
//! costs: progress redraws collapse to their last state, binary never inlines, and text keeps a
//! head and a tail around a [`Seam`] naming where the whole of it is.

use sha2::{Digest, Sha256};

use crate::seam::Seam;
use crate::text::bytes_head;

/// The daemon's default inline ceiling, opencode's numbers: 50 KiB and 2000 lines.
pub const DEFAULT_INLINE_BYTES: usize = 50 * 1024;

/// The hard ceiling a stored row may hold when the inline cap is off: nothing a tool prints may
/// put a multi-megabyte body in the ledger.
pub const STORED_CEILING_BYTES: usize = 256 * 1024;

/// What an envelope and its notes may add over the inline cap before the stored form spills.
pub const STORED_SLACK_BYTES: usize = 8 * 1024;

/// Below this a binary payload is left as the tool wrote it: a sentence is cheaper than a pointer.
pub const BINARY_INLINE_FLOOR: usize = 256;

/// Tools that bound themselves with an offset and report it; the generic cap leaves them alone and
/// their stored form falls back to [`STORED_CEILING_BYTES`].
pub const EXEMPT_TOOLS: &[&str] = &["job_output", "recall"];

/// SHA-256 truncated for legibility: the hash the ledger uses too, and long enough that a collision
/// is not the failure mode anybody meets.
pub fn content_hash(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())[..16].to_string()
}

/// The most bytes one stored row may hold, from the inline cap the call's tool was given.
pub fn stored_cap(inline: Option<usize>) -> usize {
    match inline {
        Some(n) if n > 0 => n
            .saturating_add(STORED_SLACK_BYTES)
            .min(STORED_CEILING_BYTES),
        _ => STORED_CEILING_BYTES,
    }
}

/// The cap a tool result's stored form is held to, from the tool's name alone: the generic inline
/// ceiling, except for the tools that bound themselves.
pub fn cap_for(tool: &str) -> usize {
    stored_cap((!EXEMPT_TOOLS.contains(&tool)).then_some(DEFAULT_INLINE_BYTES))
}

/// Where the full body went, when the bounded form needs a locator.
pub trait Locator {
    /// Keep one body and answer the hash the seam names, or `None` when it could not be kept.
    fn keep(&self, body: &str) -> Option<String>;
}

/// A locator that answers one fixed hash: the shape's own size is what a real store would give.
pub struct FixedHash<'a>(pub &'a str);

impl Locator for FixedHash<'_> {
    fn keep(&self, _body: &str) -> Option<String> {
        Some(self.0.to_string())
    }
}

/// A locator that cannot keep anything: the bounded form is clipped rather than pointed at.
pub struct NoLocator;

impl Locator for NoLocator {
    fn keep(&self, _body: &str) -> Option<String> {
        None
    }
}

/// What a payload becomes when it is stored or sent, and where the whole of it is when the form
/// points at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bounded {
    pub payload: String,
    /// The content hash of the full body, when the form carries a seam naming it.
    pub hash: Option<String>,
    pub full_bytes: usize,
    pub inline_bytes: usize,
}

/// The one function that bounds a tool result by bytes. `None` when the payload is already its
/// bounded form, so a caller that only counts pays nothing and one that stores writes nothing.
pub fn bound(payload: &str, cap: usize, store: &dyn Locator) -> Option<Bounded> {
    let cap = cap.max(1);
    // Progress first: a redraw stream is one line of state wearing a megabyte of frames.
    let collapsed = collapse_progress(payload);
    let body: &str = collapsed.as_deref().unwrap_or(payload);
    if let Some(kind) = binary_kind(body)
        && body.len() > BINARY_INLINE_FLOOR
    {
        return Some(stored_binary(body, kind, cap, store));
    }
    if body.len() <= cap {
        return collapsed.map(|payload| {
            let full_bytes = payload.len();
            Bounded {
                payload,
                hash: None,
                full_bytes,
                inline_bytes: full_bytes,
            }
        });
    }
    let n = body.len();
    let Some(hash) = store.keep(body) else {
        // A storage failure still bounds the row: losing the rest is worse than a silent overrun.
        return Some(Bounded {
            payload: clip_to_cap(body, cap, "the full output could not be stored"),
            hash: None,
            full_bytes: n,
            inline_bytes: 0,
        });
    };
    let widest = Seam {
        bytes: n,
        lines: n,
        hash: "0".repeat(16),
        offset: n,
    };
    let reserve = widest.render().len() + 2;
    let Some(byte_budget) = cap.checked_sub(reserve).filter(|b| *b > 0) else {
        return Some(Bounded {
            payload: clip_to_cap(body, cap, "the full output is in the spill store"),
            hash: None,
            full_bytes: n,
            inline_bytes: 0,
        });
    };
    let (h, t) = head_tail(body, byte_budget, usize::MAX);
    let (head, middle, tail) = (&body[..h], &body[h..t], &body[t..]);
    let seam = Seam {
        bytes: middle.len(),
        lines: middle.lines().count(),
        hash: hash.clone(),
        offset: h,
    }
    .render();
    let join = if head.is_empty() || head.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let inline = format!("{head}{join}{seam}\n{tail}");
    let inline = if inline.len() <= cap {
        inline
    } else {
        clip_to_cap(body, cap, "the full output is in the spill store")
    };
    Some(Bounded {
        payload: inline,
        hash: Some(hash),
        full_bytes: n,
        inline_bytes: head.len() + tail.len(),
    })
}

/// The bounded form a request carries for a payload under `cap`, with `hash` as the locator the
/// seam names. `None` when the payload is already its bounded form.
pub fn bounded_form(payload: &str, cap: usize, hash: &str) -> Option<String> {
    bound(payload, cap, &FixedHash(hash)).map(|b| b.payload)
}

/// How many bytes a payload occupies once bounded, without keeping the full body anywhere.
pub fn bounded_len(payload: &str, cap: usize) -> usize {
    let zero = "0".repeat(16);
    bound(payload, cap, &FixedHash(&zero)).map_or(payload.len(), |b| b.payload.len())
}

/// A binary body as one summary line and the seam that reaches the whole of it.
fn stored_binary(body: &str, kind: &str, cap: usize, store: &dyn Locator) -> Bounded {
    let n = body.len();
    let head = head_hex(body.as_bytes(), 24);
    let Some(hash) = store.keep(body) else {
        return Bounded {
            payload: clip_to_cap(
                &format!("[binary output: {kind}, {n} bytes; not inlined and not stored]"),
                cap,
                "binary output",
            ),
            hash: None,
            full_bytes: n,
            inline_bytes: 0,
        };
    };
    let summary = format!("[binary output: {kind}, {n} bytes; not inlined. First bytes: {head}]");
    let seam = Seam {
        bytes: n,
        lines: 0,
        hash: hash.clone(),
        offset: 0,
    }
    .render();
    let inline = format!("{summary}\n{seam}");
    let inline = if inline.len() <= cap {
        inline
    } else {
        clip_to_cap(&summary, cap, "binary output")
    };
    Bounded {
        payload: inline,
        hash: Some(hash),
        full_bytes: n,
        inline_bytes: 0,
    }
}

/// The mime a binary body's first bytes name, or `application/octet-stream` for one this does not
/// know. The lossy decode turns a non-UTF-8 lead byte into U+FFFD, so the replacement prefix is
/// matched too - the rest of the magic survives it.
fn sniff_binary(b: &[u8]) -> &'static str {
    if b.starts_with(b"%PDF-") {
        return "application/pdf";
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") || b.starts_with(b"\xef\xbf\xbdPNG\r\n") {
        return "image/png";
    }
    if b.starts_with(b"\xff\xd8\xff") || b.starts_with(b"\xef\xbf\xbd\xef\xbf\xbd\xef\xbf\xbd") {
        return "image/jpeg";
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        return "image/webp";
    }
    if b.starts_with(b"PK\x03\x04") {
        return "application/zip";
    }
    if b.starts_with(b"\x7fELF") {
        return "application/x-elf";
    }
    if b.len() >= 8 && &b[4..8] == b"ftyp" {
        return "video/mp4";
    }
    if b.starts_with(b"OggS") {
        return "audio/ogg";
    }
    if b.starts_with(b"fLaC") {
        return "audio/flac";
    }
    if b.starts_with(b"\x1f\x8b") {
        return "application/gzip";
    }
    "application/octet-stream"
}

/// `Some(mime)` when the text is binary: a NUL, the replacement character a lossy decode leaves,
/// or a payload whose control characters are more than a stray byte.
fn binary_kind(s: &str) -> Option<&'static str> {
    let b = s.as_bytes();
    if b.contains(&0) || s.contains('\u{FFFD}') {
        return Some(sniff_binary(b));
    }
    let ctrl = b
        .iter()
        .filter(|c| **c < 0x20 && !matches!(**c, b'\n' | b'\r' | b'\t' | 0x1b))
        .count();
    (ctrl > 8 && ctrl * 100 > b.len()).then(|| sniff_binary(b))
}

/// The first bytes in hex, so a reader sees what kind of bytes they are without any of them being
/// inlined.
fn head_hex(b: &[u8], n: usize) -> String {
    b.iter()
        .take(n)
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A redraw stream as its last state: `\r` frames keep only the final frame, and a line repeated
/// three or more times stands once with its count.
fn collapse_progress(s: &str) -> Option<String> {
    if !s.contains('\r') {
        // A line repeated three times is the other half; the first pass is what finds one.
        return collapse_repeats(s);
    }
    let mut redraws = 0usize;
    let mut lines: Vec<&str> = Vec::new();
    for raw in s.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let frames = line.split('\r');
        let last = frames.clone().next_back().unwrap_or("");
        redraws += frames.count().saturating_sub(1);
        lines.push(last);
    }
    let mut repeats = 0usize;
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let mut n = 1;
        while i + n < lines.len() && lines[i + n] == lines[i] {
            n += 1;
        }
        if n >= 3 && !lines[i].trim().is_empty() {
            out.push(format!("{}  [x{n}]", lines[i]));
            repeats += n - 1;
            i += n;
        } else {
            out.push(lines[i].to_string());
            i += 1;
        }
    }
    if redraws == 0 && repeats == 0 {
        return None;
    }
    let mut joined = out.join("\n");
    if redraws > 0 {
        joined.push_str(&format!(
            "\n[{redraws} redraw(s) collapsed; the last state is kept]"
        ));
    }
    (joined.len() < s.len()).then_some(joined)
}

/// A run of three or more identical lines as one line with its count. The cheap half of
/// [`collapse_progress`]: it never allocates for a payload with no repeated line.
fn collapse_repeats(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut changed = false;
    let mut lines = s.split('\n');
    let mut prev: Option<&str> = None;
    let mut run = 0usize;
    let mut flush = |out: &mut String, line: &str, run: usize| {
        if run >= 3 && !line.trim().is_empty() {
            out.push_str(&format!("{line}  [x{run}]"));
            changed = true;
        } else {
            for n in 0..run {
                if n > 0 {
                    out.push('\n');
                }
                out.push_str(line);
            }
        }
    };
    for line in lines.by_ref() {
        match prev {
            Some(p) if p == line => run += 1,
            Some(p) => {
                flush(&mut out, p, run);
                out.push('\n');
                prev = Some(line);
                run = 1;
            }
            None => {
                prev = Some(line);
                run = 1;
            }
        }
    }
    if let Some(p) = prev {
        flush(&mut out, p, run);
    }
    changed.then_some(out)
}

/// A hard byte bound for a payload that could not be spilled: a head and a tail around the reason.
fn clip_to_cap(s: &str, cap: usize, why: &str) -> String {
    if s.len() <= cap {
        return s.to_string();
    }
    let mark = format!("\n[... cut at {cap} bytes; {why} ...]\n");
    if cap <= mark.len() + 2 {
        return bytes_head(s, cap).to_string();
    }
    let room = cap - mark.len();
    let head = floor_char_boundary(s, room.div_ceil(2));
    let tail_at = ceil_char_boundary(s, s.len().saturating_sub(room / 2));
    let tail = if tail_at >= head { &s[tail_at..] } else { "" };
    let out = format!("{}{mark}{tail}", &s[..head]);
    if out.len() <= cap {
        out
    } else {
        bytes_head(&out, cap).to_string()
    }
}

/// Where the head ends and the tail starts: half of each budget each way, on a char boundary
/// and, where that costs less than half, on a line boundary, so `[h..t]` is a run of whole
/// lines `read_spill` can hand back as they were.
fn head_tail(s: &str, bytes: usize, lines: usize) -> (usize, usize) {
    let (head_bytes, tail_bytes) = (bytes.div_ceil(2), bytes / 2);
    let (head_lines, tail_lines) = (lines.div_ceil(2), lines / 2);

    let mut h = floor_char_boundary(s, head_bytes);
    match after_nth_newline(s, head_lines) {
        Some(i) if i <= h => h = i,
        _ => {
            if let Some(i) = s[..h].rfind('\n')
                && (i + 1) * 2 >= h
            {
                h = i + 1;
            }
        }
    }

    let mut t = ceil_char_boundary(s, s.len().saturating_sub(tail_bytes));
    let last = start_of_last_lines(s, tail_lines);
    if last >= t {
        t = last;
    } else if t > 0
        && s.as_bytes()[t - 1] != b'\n'
        && let Some(i) = s[t..].find('\n')
        && i * 2 <= s.len() - t
    {
        t += i + 1;
    }
    (h, t.max(h))
}

/// The byte after the `n`th newline, or `None` when there are fewer.
fn after_nth_newline(s: &str, n: usize) -> Option<usize> {
    if n == 0 {
        return Some(0);
    }
    s.match_indices('\n').nth(n - 1).map(|(i, _)| i + 1)
}

/// Where the last `n` lines start; a trailing newline ends the last line rather than opening one.
fn start_of_last_lines(s: &str, n: usize) -> usize {
    if n == 0 {
        return s.len();
    }
    let body = s.strip_suffix('\n').unwrap_or(s);
    body.rmatch_indices('\n')
        .nth(n - 1)
        .map_or(0, |(i, _)| i + 1)
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Invariant 1: one stored row is bounded by bytes, not by lines, and a single megabyte line is
    /// cut rather than dropped.
    #[test]
    fn a_single_huge_line_is_bounded_with_a_pointer() {
        let line = "x".repeat(5 * 1024 * 1024);
        let hash = content_hash(line.as_bytes());
        let out = bounded_form(&line, 58 * 1024, &hash).expect("over the cap, so bounded");
        assert!(out.len() <= 58 * 1024, "{} bytes", out.len());
        assert!(
            out.contains("read_spill hash="),
            "{}",
            &out[..200.min(out.len())]
        );
        assert!(out.contains(&hash), "the seam names the body's own hash");
    }

    /// A stored row never holds more than its cap, whatever the cap is set to.
    #[test]
    fn a_row_never_exceeds_its_cap() {
        for cap in [1, 16, 200, 1_000, 58 * 1024] {
            let out = bounded_len(&"y".repeat(300_000), cap);
            assert!(out <= cap, "cap {cap}: {out} bytes");
        }
        assert_eq!(stored_cap(Some(0)), STORED_CEILING_BYTES);
        assert_eq!(stored_cap(None), STORED_CEILING_BYTES);
        assert_eq!(stored_cap(Some(50 * 1024)), 58 * 1024);
        assert_eq!(cap_for("bash"), 58 * 1024);
        assert_eq!(cap_for("job_output"), STORED_CEILING_BYTES);
        assert_eq!(cap_for("recall"), STORED_CEILING_BYTES);
    }

    /// Binary output is never inlined: the row is a summary of type, size and head, plus the seam.
    #[test]
    fn binary_output_is_a_summary_and_a_pointer() {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(std::iter::repeat_n(0u8, 4_000));
        let lossy = String::from_utf8_lossy(&bytes).into_owned();
        let hash = content_hash(lossy.as_bytes());
        let out = bounded_form(&lossy, 58 * 1024, &hash).expect("binary never inlines");
        assert!(out.starts_with("[binary output: image/png, "), "{out}");
        assert!(out.contains("First bytes:"), "{out}");
        assert!(out.contains(&hash), "{out}");
        // A binary body under the floor stays as the tool wrote it.
        assert_eq!(bounded_form("\u{FFFD}\u{FFFD}", 58 * 1024, "h"), None);
    }

    /// Progress redraws collapse to the last state and a count, not a megabyte of frames.
    #[test]
    fn progress_redraws_collapse_to_the_last_state() {
        let mut frames = String::new();
        for i in 0..10_000 {
            frames.push_str(&format!("\rprogress {i}%"));
        }
        frames.push_str("\rdone\n");
        let out = bounded_form(&frames, 58 * 1024, "h").expect("collapsed");
        assert!(out.starts_with("done"), "{out}");
        assert!(out.contains("redraw(s) collapsed"), "{out}");
        assert!(out.len() < 200, "{}", out.len());
    }

    /// A line repeated many times stands once with its count.
    #[test]
    fn repeated_lines_collapse_with_a_count() {
        let spam = "waiting for the door\n".repeat(500);
        let out = bounded_form(&spam, 58 * 1024, "h").expect("collapsed");
        assert!(out.contains("[x500]"), "{out}");
        assert!(out.len() < 100, "{}", out.len());
        // A payload with no repetition and no redraw is already its form.
        assert_eq!(bounded_form("a\nb\nc\n", 58 * 1024, "h"), None);
    }

    /// A locator that refuses still leaves a bounded form, never the whole body.
    #[test]
    fn a_refusing_locator_still_bounds() {
        let out = bound(&"z".repeat(200_000), 4_000, &NoLocator).expect("over the cap");
        assert!(out.payload.len() <= 4_000, "{} bytes", out.payload.len());
        assert!(out.hash.is_none());
        assert!(
            out.payload.contains("could not be stored"),
            "{}",
            out.payload
        );
    }

    #[test]
    fn multibyte_output_is_cut_on_a_character_boundary() {
        let full = "日本語のテキスト\n".repeat(200);
        let out = bounded_form(&full, 400, "h").expect("over the cap");
        assert!(out.is_char_boundary(0));
        assert!(out.len() <= 400);
    }
}
