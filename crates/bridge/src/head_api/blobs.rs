//! A session's blobs by content id: `GET`/`HEAD /v1/sessions/{model}/blobs/{id}` streams one from
//! the box's store, and `POST /v1/sessions/{model}/blobs` puts an upload there.
//!
//! The id is the SHA-256 of the bytes, so the bytes behind a URL never change: the answer carries
//! `ETag: "<id>"` and an immutable cache, and one `Range` is honoured. A session may read only the
//! ids its own rows name, so another session's blob is not here (404), as with `media::find`.

use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;

use letibot_sessionlog::view::Snapshot;
use letibot_transcript::blob::{self, BlobState};
use letibot_transcript::seam::Seam;
use letibot_transcript::{TranscriptItem, UserPart};

/// The most bytes one upload may carry.
pub const MAX_BLOB_UPLOAD: usize = 64 * 1024 * 1024;

/// One write to the socket: the route never holds more of a blob than this.
const CHUNK: usize = 64 * 1024;

/// What a session's rows say about one blob they name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Named {
    pub mime: Option<String>,
    pub name: Option<String>,
    pub state: Option<BlobState>,
    /// The host a blob not yet home is on.
    pub host: Option<String>,
}

/// The ref the session's rows hold for `id`, or `None` when no row names it.
pub fn named(snap: &Snapshot, id: &str) -> Option<Named> {
    let mut found: Option<Named> = None;
    let mut note = |n: Named| {
        let f = found.get_or_insert_with(Named::default);
        f.mime = f.mime.take().or(n.mime);
        f.name = f.name.take().or(n.name);
        f.state = f.state.take().or(n.state);
        f.host = f.host.take().or(n.host);
    };
    for item in snap.items.iter().filter_map(|r| r.item.as_ref()) {
        match item {
            TranscriptItem::ToolResult {
                media,
                blobs,
                payload,
                ..
            } => {
                if let Some(m) = media.as_ref().filter(|m| m.blob.as_deref() == Some(id)) {
                    note(Named {
                        mime: Some(m.mime.clone()),
                        ..Named::default()
                    });
                }
                for b in blobs {
                    if b.id == id {
                        note(Named {
                            mime: Some(b.mime.clone()),
                            name: b.name.clone(),
                            state: b.state,
                            host: b.origin.as_ref().map(|o| o.host.clone()),
                        });
                    } else if b.poster.as_deref() == Some(id) {
                        note(Named {
                            mime: Some("image/jpeg".into()),
                            ..Named::default()
                        });
                    }
                }
                // A row from before `blobs` names its spill only in the seam line.
                if payload
                    .lines()
                    .filter_map(Seam::parse)
                    .any(|s| s.hash == id)
                {
                    note(Named {
                        mime: Some("text/plain; charset=utf-8".into()),
                        ..Named::default()
                    });
                }
            }
            TranscriptItem::User { parts, .. } => {
                for p in parts {
                    match p {
                        UserPart::Image {
                            media_type,
                            data_ref,
                        } if blob::data_ref_blob(data_ref) == Some(id) => note(Named {
                            mime: Some(media_type.clone()),
                            ..Named::default()
                        }),
                        UserPart::Document {
                            media_type,
                            data_ref,
                            filename,
                        } if blob::data_ref_blob(data_ref) == Some(id) => note(Named {
                            mime: Some(media_type.clone()),
                            name: Some(filename.clone()),
                            ..Named::default()
                        }),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// One `Range` against a blob of `size` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Whole,
    /// `start..=end`, both inside the blob.
    Part(u64, u64),
    Unsatisfiable,
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n`. Anything else, a list of ranges included, is
/// unsatisfiable: one range is what a player asks for, and a guess at the rest would be wrong bytes.
pub fn range(header: Option<&str>, size: u64) -> Range {
    let Some(h) = header.map(str::trim) else {
        return Range::Whole;
    };
    let Some(spec) = h.strip_prefix("bytes=") else {
        return Range::Unsatisfiable;
    };
    let Some((a, b)) = spec.trim().split_once('-') else {
        return Range::Unsatisfiable;
    };
    let num = |s: &str| s.trim().parse::<u64>().ok();
    let (start, end) = match (a.trim().is_empty(), b.trim().is_empty()) {
        (true, false) => match num(b) {
            Some(0) | None => return Range::Unsatisfiable,
            Some(n) => (size.saturating_sub(n), size.saturating_sub(1)),
        },
        (false, true) => match num(a) {
            Some(s) => (s, size.saturating_sub(1)),
            None => return Range::Unsatisfiable,
        },
        (false, false) => match (num(a), num(b)) {
            (Some(s), Some(e)) if s <= e => (s, e.min(size.saturating_sub(1))),
            _ => return Range::Unsatisfiable,
        },
        (true, true) => return Range::Unsatisfiable,
    };
    if size == 0 || start >= size {
        return Range::Unsatisfiable;
    }
    Range::Part(start, end)
}

/// Why a named blob cannot be answered: the status, the code and the sentence.
pub fn refusal(id: &str, named: &Named) -> (u16, &'static str, String) {
    if let Some(t) = store().and_then(|s| s.tombstone(id)) {
        return (
            404,
            "blob_gone",
            format!(
                "blob {id} ({} bytes) was deleted at {} ms ({}); the row keeps its description",
                t.bytes, t.at_ms, t.why
            ),
        );
    }
    match (&named.state, &named.host) {
        (Some(BlobState::OnHost | BlobState::Fetching), Some(host)) => (
            503,
            "blob_on_host",
            format!("blob {id} is still on `{host}` and not on this box yet; ask again later"),
        ),
        _ => (
            404,
            "no_media",
            format!("blob {id} is named by this session and not held on this box"),
        ),
    }
}

/// The box's store, the one the daemon writes.
fn store() -> Option<letibot_blob::Store> {
    letibot_paths::data_dir().map(|d| letibot_blob::Store::open(d.join(letibot_blob::DIR)))
}

/// What a request asked of one blob.
pub struct Ask<'a> {
    pub head_only: bool,
    pub range: Option<&'a str>,
    pub if_none_match: Option<&'a str>,
}

/// Answer one blob the session names. Streams from the file at the offset, [`CHUNK`] at a time.
pub fn answer(stream: &mut TcpStream, id: &str, named: &Named, ask: &Ask<'_>) {
    let Some(path) = blob::path_of(id) else {
        let (status, code, why) = refusal(id, named);
        return super::api_error(stream, status, code, &why);
    };
    let Ok(mut file) = std::fs::File::open(&path) else {
        let (status, code, why) = refusal(id, named);
        return super::api_error(stream, status, code, &why);
    };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let meta = store().and_then(|s| s.stat(id).ok()).and_then(|s| s.meta);
    let mime = named
        .mime
        .clone()
        .or_else(|| meta.as_ref().map(|m| m.mime.clone()))
        .unwrap_or_else(|| "application/octet-stream".into());
    let name = named
        .name
        .clone()
        .or_else(|| meta.as_ref().and_then(|m| m.name.clone()));
    let etag = format!("\"{id}\"");
    let mut lines = format!(
        "ETag: {etag}\r\nCache-Control: private, max-age=31536000, immutable\r\nAccept-Ranges: bytes\r\n"
    );
    if ask
        .if_none_match
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"))
    {
        let _ = super::reply::head(stream, 304, &lines);
        return;
    }
    lines.push_str(&format!("Content-Type: {mime}\r\n"));
    if let Some(name) = &name {
        lines.push_str(&super::reply::disposition(name));
    }
    let (status, start, len) = match range(ask.range, size) {
        Range::Whole => (200, 0, size),
        Range::Part(s, e) => {
            lines.push_str(&format!("Content-Range: bytes {s}-{e}/{size}\r\n"));
            (206, s, e - s + 1)
        }
        Range::Unsatisfiable => {
            let lines = format!("Content-Range: bytes */{size}\r\nContent-Length: 0\r\n");
            let _ = super::reply::head(stream, 416, &lines);
            return;
        }
    };
    lines.push_str(&format!("Content-Length: {len}\r\n"));
    if super::reply::head(stream, status, &lines).is_err() || ask.head_only {
        let _ = stream.flush();
        return;
    }
    let _ = send(stream, &mut file, start, len);
    let _ = stream.flush();
}

fn send(
    stream: &mut TcpStream,
    file: &mut std::fs::File,
    start: u64,
    len: u64,
) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(start))?;
    let mut left = len;
    let mut buf = vec![0u8; CHUNK];
    while left > 0 {
        let want = (left as usize).min(CHUNK);
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

/// An upload into the box's store for `session`: the id, the sniffed mime, the size and the kind.
/// The name is a hint for the sidecar; the mime is the bytes', never the client's claim.
pub fn put(session: &str, name: Option<&str>, body: &[u8]) -> Result<serde_json::Value, String> {
    let store = store().ok_or("this box has no data directory to keep a blob in")?;
    let hints = letibot_blob::Hints {
        name: name
            .map(|n| n.chars().filter(|c| !c.is_control()).take(255).collect())
            .filter(|n: &String| !n.is_empty()),
        producer: letibot_blob::Producer {
            tool: Some("upload".into()),
            session: Some(session.to_string()),
            call_id: None,
        },
        ..Default::default()
    };
    let put = store.put(body, hints).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "id": put.id,
        "mime": put.meta.mime,
        "bytes": put.meta.bytes,
        "kind": put.meta.kind,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_range_is_read_and_anything_else_is_unsatisfiable() {
        assert_eq!(range(None, 10), Range::Whole);
        assert_eq!(range(Some("bytes=0-"), 10), Range::Part(0, 9));
        assert_eq!(range(Some("bytes=2-4"), 10), Range::Part(2, 4));
        assert_eq!(range(Some("bytes=8-100"), 10), Range::Part(8, 9));
        assert_eq!(range(Some("bytes=-3"), 10), Range::Part(7, 9));
        assert_eq!(range(Some("bytes=-30"), 10), Range::Part(0, 9));
        for bad in [
            "bytes=10-",
            "bytes=5-2",
            "bytes=-0",
            "bytes=-",
            "bytes=0-1,4-5",
            "items=0-1",
            "bytes=x-1",
        ] {
            assert_eq!(range(Some(bad), 10), Range::Unsatisfiable, "{bad}");
        }
        assert_eq!(range(Some("bytes=0-"), 0), Range::Unsatisfiable);
    }

    /// A blob past the old 64 MiB media cap streams: the route writes from the file a chunk at a
    /// time, so its size bounds nothing but the time.
    #[test]
    fn a_blob_bigger_than_the_media_cap_streams_whole_and_by_range() {
        let root = std::env::temp_dir().join(format!("head-api-blob-big-{}", std::process::id()));
        let id = "9".repeat(64);
        let path = letibot_blob::Store::open(&root).path(&id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let size = super::super::media::MAX_MEDIA_BYTES + 5 * 1024 * 1024;
        let f = std::fs::File::create(&path).unwrap();
        f.set_len(size).unwrap();
        drop(f);
        blob::register_root(&root);

        let ask = |range: Option<&'static str>, head_only: bool| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            let reader = std::thread::spawn(move || {
                let mut c = TcpStream::connect(addr).unwrap();
                let mut raw = Vec::new();
                c.read_to_end(&mut raw).unwrap();
                raw
            });
            let (mut s, _) = l.accept().unwrap();
            let named = Named {
                mime: Some("video/mp4".into()),
                ..Named::default()
            };
            answer(
                &mut s,
                &id,
                &named,
                &Ask {
                    head_only,
                    range,
                    if_none_match: None,
                },
            );
            drop(s);
            let raw = reader.join().unwrap();
            let at = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            (
                String::from_utf8_lossy(&raw[..at]).into_owned(),
                raw.len() - at - 4,
            )
        };
        let (head, body) = ask(Some("bytes=-16"), false);
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert!(
            head.contains(&format!(
                "Content-Range: bytes {}-{}/{size}",
                size - 16,
                size - 1
            )),
            "{head}"
        );
        assert_eq!(body, 16);
        let (head, body) = ask(None, true);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains(&format!("Content-Length: {size}")), "{head}");
        assert_eq!(body, 0);
        let (_, body) = ask(None, false);
        assert_eq!(body as u64, size);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_blob_is_named_by_a_picture_a_ref_a_poster_a_seam_or_a_prompt_part() {
        use letibot_sessionlog::view::SnapshotItem;
        let id = "a".repeat(64);
        let other = "b".repeat(64);
        let row = |item: TranscriptItem| SnapshotItem {
            item_id: "r".into(),
            kind: "tool_result".into(),
            ledger_head: String::new(),
            ts: 0,
            item: Some(item),
            citations: Vec::new(),
        };
        let mut r = letibot_transcript::blob::BlobRef::text(&id, "ffmpeg", "");
        r.kind = "video".into();
        r.mime = "video/mp4".into();
        r.name = Some("out.mp4".into());
        r.poster = Some(other.clone());
        r.state = Some(BlobState::OnHost);
        r.origin = Some(letibot_transcript::blob::BlobOrigin {
            host: "lab1x2".into(),
        });
        let mut snap = letibot_sessionlog::hub::Hub::new("s").snapshot();
        snap.items.push(row(TranscriptItem::ToolResult {
            call_id: "c".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: String::new(),
            edits: Vec::new(),
            origin: None,
            media: None,
            blobs: vec![r],
            ran_ms: None,
            decision: None,
        }));
        let n = named(&snap, &id).expect("the ref names it");
        assert_eq!(n.mime.as_deref(), Some("video/mp4"));
        assert_eq!(n.name.as_deref(), Some("out.mp4"));
        assert_eq!(n.host.as_deref(), Some("lab1x2"));
        assert!(
            named(&snap, &other).is_some(),
            "the poster is the session's too"
        );
        assert!(
            named(&snap, &"c".repeat(64)).is_none(),
            "not this session's"
        );
        let (status, code, why) = refusal(&id, &n);
        assert_eq!((status, code), (503, "blob_on_host"), "{why}");
        assert!(why.contains("lab1x2"), "{why}");
    }
}
