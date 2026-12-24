//! What a call made that is not text: the `letibot-media` fence that names it, and the route that
//! answers the bytes.
//!
//! The fence is a POINTER. A base64 picture written into a completion goes through every renderer,
//! every log line and every scrollback between here and the browser, and the session's row already
//! holds it once. So the fence says what the item is — kind, mime, name, size — and hands out an
//! id; `GET /v1/sessions/{model}/media/{id}` answers the bytes with the item's own Content-Type.
//!
//! The id is `m-` and the front of a SHA-256 over the session, the call and the slot. It is not a
//! path and carries none of one: the route re-derives it from the session's own rows, so an id
//! from another session matches nothing here and a chat cannot turn one into a file it was not
//! shown.
//!
//! Two sources, in the order a call produces them:
//!
//! * the row's own `media` — the picture or the PDF that `read`, `screen` and an attached file put
//!   there. Those bytes are in the row, so the route answers from the row.
//! * the file the call's ARGUMENTS name: `cube.stl` a CAD tool wrote, the clip one rendered. A
//!   model or a video is never in `ToolResult::media`, because that field rides the model's
//!   multimodal payload (R669, `media::media_in_order`), so the path the arguments carry is all the
//!   row has. The route reads it from the session's own workspace and refuses one outside it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use letibot_sessionlog::view::Snapshot;
use letibot_transcript::blob::BlobRef;
use letibot_transcript::media::Media;
use letibot_transcript::{ToolOutcome, TranscriptItem};
use letibot_wire::contract::Described;
use serde_json::Value;

/// The most bytes one media answer carries. A file above it is a 413 naming the cap: a chat that
/// asks for a rendered feature film gets a sentence, not a connection stalled for an hour.
pub const MAX_MEDIA_BYTES: u64 = 64 * 1024 * 1024;

/// Where one item's bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The row's own `data:` reference: the bytes are in the session's row.
    Inline(String),
    /// The file the call named, exactly as it named it — relative to the workspace, or absolute.
    Path(String),
    /// A blob in the box's store: the route streams it from there (`blobs`).
    Blob(String),
}

/// One thing a call made that a chat can look at. No bytes: the fence names, the route brings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The opaque id the route is asked by: [`id`].
    pub id: String,
    /// `image`, `model`, `video` or `file` — the words a card is drawn from.
    pub kind: &'static str,
    pub mime: String,
    /// The file's own name, never its path: the fence is readable by every token that may chat,
    /// and the workspace layout is not a fact a completion should carry.
    pub name: String,
    /// The file's size, when it could be measured. Absent is not 0.
    pub bytes: Option<u64>,
    /// Pixels, for a picture whose header carried them.
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub source: Source,
    /// The blob id the bytes are, so a client may fetch `…/blobs/{id}` and cache by it.
    pub blob: Option<String>,
    /// A video's poster frame, its own blob.
    pub poster: Option<String>,
    pub duration_ms: Option<u64>,
    /// Whether the route can answer the bytes now: a blob on another host, or a file gone from
    /// the workspace, is named and not here.
    pub available: bool,
}

impl Item {
    fn contract(&self) -> letibot_wire::contract::MediaItem {
        letibot_wire::contract::MediaItem {
            id: self.id.clone(),
            kind: self.kind,
            mime: self.mime.clone(),
            name: self.name.clone(),
            bytes: self.bytes,
            width: self.width,
            height: self.height,
            blob: self.blob.clone(),
            poster: self.poster.clone(),
            duration_ms: self.duration_ms,
            available: self.available,
            proposal: None,
        }
    }

    /// The markdown line a client that parses no fence sees.
    fn line(&self) -> String {
        let mut s = format!("> media: {} - {} {}", self.name, self.kind, self.mime);
        if let (Some(w), Some(h)) = (self.width, self.height) {
            s.push_str(&format!(", {w}×{h}"));
        }
        if let Some(bytes) = self.bytes {
            s.push_str(&format!(", {}", said_bytes(bytes)));
        }
        s
    }
}

/// The id of one call's media. A hash, not a path, and not the same in two sessions: the session
/// id is in what is hashed.
pub fn id(session: &str, call_id: &str, slot: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"letibot-media v1\n");
    hash.update(session.as_bytes());
    hash.update(b"\n");
    hash.update(call_id.as_bytes());
    hash.update(b"\n");
    hash.update(slot.as_bytes());
    let digest = hash.finalize();
    let mut hex = String::with_capacity(24);
    for byte in digest.iter().take(12) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("m-{hex}")
}

/// What one call made that a chat can look at.
///
/// At most one item, in this order of preference: the row's own media wins over the file the
/// arguments name, because for a `read` of a PNG both speak of the same bytes and two cards for
/// one picture is one card too many. The fence is a LIST so that a call which grows a second
/// output needs no new contract, only a second slot.
#[cfg(test)]
pub fn items(
    session: &str,
    call_id: &str,
    args: &str,
    workspace: &Path,
    media: Option<&Media>,
) -> Vec<Item> {
    items_with(session, call_id, args, workspace, media, &[])
}

/// [`items`] for a row that also names blobs: a video, model or file blob is the item when the row
/// has no picture, ahead of the path the arguments name, because the blob is the copy on this box.
pub fn items_with(
    session: &str,
    call_id: &str,
    args: &str,
    workspace: &Path,
    media: Option<&Media>,
    blobs: &[BlobRef],
) -> Vec<Item> {
    let named = named_path(args);
    let item = match media {
        Some(media) => {
            let (source, blob) = match &media.blob {
                Some(b) if media.data_ref.is_empty() => (Source::Blob(b.clone()), Some(b.clone())),
                b => (Source::Inline(media.data_ref.clone()), b.clone()),
            };
            Item {
                id: id(session, call_id, "0"),
                kind: kind_of_mime(&media.mime),
                mime: media.mime.clone(),
                name: named
                    .as_deref()
                    .map(file_name)
                    .unwrap_or_else(|| unnamed_of(&media.mime)),
                bytes: Some(media.bytes as u64),
                width: media.width,
                height: media.height,
                available: match &source {
                    Source::Blob(b) => blob_here(b),
                    _ => true,
                },
                source,
                blob,
                poster: None,
                duration_ms: None,
            }
        }
        None if let Some(r) = blobs.iter().find(|b| b.kind != "text") => Item {
            id: id(session, call_id, "0"),
            kind: kind_of_mime(&r.mime),
            mime: r.mime.clone(),
            name: r
                .name
                .clone()
                .or_else(|| named.as_deref().map(file_name))
                .unwrap_or_else(|| unnamed_of(&r.mime)),
            bytes: Some(r.bytes),
            width: r.width,
            height: r.height,
            source: Source::Blob(r.id.clone()),
            blob: Some(r.id.clone()),
            poster: r.poster.clone(),
            duration_ms: r.duration_ms,
            available: blob_here(&r.id),
        },
        None => {
            // A name this table does not know is not media, and the fence says nothing about it:
            // the tool fence already carries the file and its diff.
            let Some(path) = named else {
                return Vec::new();
            };
            let Some((kind, mime)) = kind_of_name(&path) else {
                return Vec::new();
            };
            let bytes = size_of(&path, workspace);
            Item {
                id: id(session, call_id, "0"),
                kind,
                mime: mime.to_string(),
                name: file_name(&path),
                bytes,
                width: None,
                height: None,
                source: Source::Path(path),
                blob: None,
                poster: None,
                duration_ms: None,
                available: bytes.is_some(),
            }
        }
    };
    vec![item]
}

/// The item one media id names, found by re-deriving the ids of every call the rows hold — which
/// is what makes the fence and this route agree without a table between them. The arguments are on
/// the assistant's row and the media on the call's own, so a call from ten turns ago answers as
/// well as the one still running.
pub fn find(snap: &Snapshot, session: &str, media_id: &str, workspace: &Path) -> Option<Item> {
    let mut args_of: HashMap<String, String> = HashMap::new();
    for row in snap.items.iter().filter_map(|row| row.item.as_ref()) {
        match row {
            TranscriptItem::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    args_of.insert(call.id.clone(), call.arguments.clone());
                }
            }
            TranscriptItem::ToolResult {
                call_id,
                outcome,
                media,
                blobs,
                ..
            } => {
                // A call that did not run made nothing, whatever its arguments pointed at.
                if !matches!(outcome, ToolOutcome::Ok) {
                    continue;
                }
                let args = args_of
                    .get(call_id.as_str())
                    .map(String::as_str)
                    .unwrap_or_default();
                if let Some(item) =
                    items_with(session, call_id, args, workspace, media.as_ref(), blobs)
                        .into_iter()
                        .find(|item| item.id == media_id)
                {
                    return Some(item);
                }
            }
            _ => {}
        }
    }
    None
}

/// The fence: the contract, then the fallback a plain OpenAI client reads. One line per item.
pub fn block(call_id: &str, items: &[Item]) -> String {
    let json = letibot_wire::contract::Media {
        version: super::MEDIA_FENCE_VERSION,
        call_id: call_id.to_string(),
        items: items.iter().map(Item::contract).collect(),
    }
    .to_value();
    let fallback = items.iter().map(Item::line).collect::<Vec<_>>().join("\n");
    letibot_wire::fence::block(super::MEDIA_FENCE, &json.to_string(), &fallback)
}

/// What a chat that does not read the fence gets: the fallback lines alone, no markers.
pub fn plain(items: &[Item]) -> String {
    items.iter().map(Item::line).collect::<Vec<_>>().join("\n")
}

/// Why the route said no: the status, the code, and the sentence the owner reads.
#[derive(Debug)]
pub enum NoBytes {
    /// The id is not one this session's rows hold.
    Gone,
    /// The file is not inside the session's workspace.
    Outside,
    /// Bigger than [`MAX_MEDIA_BYTES`].
    TooLarge(u64),
    /// The workspace or the file could not be read at all.
    Unreadable(String),
}

impl NoBytes {
    /// The status and code this refusal answers with.
    pub fn status(&self) -> (u16, &'static str) {
        match self {
            NoBytes::Gone => (404, "no_media"),
            NoBytes::Outside => (403, "outside_workspace"),
            NoBytes::TooLarge(_) => (413, "too_large"),
            NoBytes::Unreadable(_) => (502, "no_media"),
        }
    }

    pub fn message(&self) -> String {
        match self {
            NoBytes::Gone => "this session holds no media with that id".to_string(),
            NoBytes::Outside => {
                "that file is outside the session's workspace: head-api answers media from the \
                 session's own tree only"
                    .to_string()
            }
            NoBytes::TooLarge(bytes) => format!(
                "the file is {bytes} bytes and head-api answers at most {MAX_MEDIA_BYTES}; the \
                 tool fence names the path so it can be fetched another way"
            ),
            NoBytes::Unreadable(why) => why.clone(),
        }
    }
}

/// The bytes behind one item. A row's own media is handed over as it stands; a file is resolved
/// against the session's workspace, and one that resolves outside it is refused rather than read.
pub fn read(item: &Item, workspace: &Path) -> Result<Vec<u8>, NoBytes> {
    match &item.source {
        // The route answers a blob from the store before it gets here; this is the whole-read
        // fallback for a caller that wants bytes.
        Source::Blob(id) => {
            let path = letibot_transcript::blob::path_of(id).ok_or(NoBytes::Gone)?;
            let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if len > MAX_MEDIA_BYTES {
                return Err(NoBytes::TooLarge(len));
            }
            std::fs::read(&path).map_err(|e| NoBytes::Unreadable(format!("reading blob {id}: {e}")))
        }
        Source::Inline(data_ref) => {
            let bytes = letibot_transcript::media::decode_base64(payload_of(data_ref));
            if bytes.len() as u64 > MAX_MEDIA_BYTES {
                return Err(NoBytes::TooLarge(bytes.len() as u64));
            }
            Ok(bytes)
        }
        Source::Path(named) => {
            // Canonicalising BOTH sides is what makes a symlink or a `..` inside a relative path
            // answer the same question the workspace root does, instead of a string prefix.
            let root = workspace.canonicalize().map_err(|e| {
                NoBytes::Unreadable(format!(
                    "the session's workspace `{}` is not readable here: {e}",
                    workspace.display()
                ))
            })?;
            let asked = Path::new(named);
            let joined = if asked.is_absolute() {
                PathBuf::from(asked)
            } else {
                root.join(asked)
            };
            let file = joined.canonicalize().map_err(|_| NoBytes::Gone)?;
            if !file.starts_with(&root) {
                return Err(NoBytes::Outside);
            }
            let meta = std::fs::metadata(&file)
                .map_err(|e| NoBytes::Unreadable(format!("reading `{}`: {e}", file.display())))?;
            if !meta.is_file() {
                return Err(NoBytes::Gone);
            }
            if meta.len() > MAX_MEDIA_BYTES {
                return Err(NoBytes::TooLarge(meta.len()));
            }
            std::fs::read(&file)
                .map_err(|e| NoBytes::Unreadable(format!("reading `{}`: {e}", file.display())))
        }
    }
}

/// The keys whose value is the file a call read or wrote, in the order they are trusted: the
/// daemon's own subject keys (`SUBJECT_KEYS` in `sessionlog::event`) first, then the words the CAD
/// and render servers use for an output.
const PATH_KEYS: [&str; 10] = [
    "path",
    "file_path",
    "file",
    "output_path",
    "output_file",
    "output",
    "save_path",
    "dest",
    "destination",
    "filename",
];

/// The keys that never name a file, whatever their value ends in: a command that mentions
/// `cube.stl` is not a call that made `cube.stl`.
const NOT_A_PATH: [&str; 11] = [
    "command", "cmd", "text", "content", "prompt", "message", "code", "script", "url", "query",
    "pattern",
];

/// The file the call's arguments name, as they named it. A value counts only when its extension
/// says it is one of the media kinds, which is what makes the broad second pass over the arguments
/// safe: `{"out": "cube.stl"}` from a CAD server is a media file, `{"topic": "stl"}` is not.
fn named_path(args: &str) -> Option<String> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(args) else {
        return None;
    };
    for key in PATH_KEYS {
        if let Some(value) = map.get(key).and_then(Value::as_str)
            && kind_of_name(value.trim()).is_some()
        {
            return Some(value.trim().to_string());
        }
    }
    map.iter()
        .filter(|(key, _)| !NOT_A_PATH.contains(&key.as_str()))
        .find_map(|(_, value)| {
            let value = value.as_str()?.trim();
            kind_of_name(value).is_some().then(|| value.to_string())
        })
}

/// `image`, `model`, `video`, `file`. A mime this does not know is a `file`: it is still bytes a
/// person may want, and the kind only says what a chat should call it.
fn kind_of_mime(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        "image"
    } else if mime.starts_with("video/") {
        "video"
    } else if mime.starts_with("model/") {
        "model"
    } else {
        "file"
    }
}

/// The kind and mime a NAME claims, by extension: the TUI's rule (R669) with the pictures and the
/// PDF `read` already handles added, so a preview a CAD server wrote beside its STL names itself.
/// `None` says the name claims nothing, and no item is made of it.
fn kind_of_name(name: &str) -> Option<(&'static str, &'static str)> {
    let name = file_name(name);
    let ext = name.rsplit('.').next().unwrap_or("");
    // A name with no dot claims no extension: `stl` as a value is a word, not a file.
    if ext == name.as_str() {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(("image", "image/png")),
        "jpg" | "jpeg" => Some(("image", "image/jpeg")),
        "gif" => Some(("image", "image/gif")),
        "webp" => Some(("image", "image/webp")),
        "svg" => Some(("image", "image/svg+xml")),
        "stl" => Some(("model", "model/stl")),
        "obj" => Some(("model", "model/obj")),
        "3mf" => Some(("model", "model/3mf")),
        "mp4" | "m4v" => Some(("video", "video/mp4")),
        "webm" => Some(("video", "video/webm")),
        "mkv" => Some(("video", "video/x-matroska")),
        "pdf" => Some(("file", "application/pdf")),
        _ => None,
    }
}

/// The last component of a path, spelled with `/` or `\` as the caller spelled it.
fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// A name for bytes whose call named no file: `screen`'s shot, an attached PDF whose row lost the
/// name. Better than an empty name, and honest about where it came from.
fn unnamed_of(mime: &str) -> String {
    let ext = mime.rsplit('/').next().unwrap_or("bin");
    format!("media.{ext}")
}

/// Whether this box's store holds a blob now.
fn blob_here(id: &str) -> bool {
    letibot_transcript::blob::path_of(id).is_some()
}

/// How big the file is, when this process can see it. `None` says the fence does not know, which
/// is not the same as saying zero.
fn size_of(path: &str, workspace: &Path) -> Option<u64> {
    let asked = Path::new(path);
    let joined = if asked.is_absolute() {
        PathBuf::from(asked)
    } else {
        workspace.join(asked)
    };
    std::fs::metadata(joined).ok().map(|meta| meta.len())
}

/// The base64 out of a `data:` reference — the same rule `Media::wire_base64` uses, for the one
/// reader that has only the string the row kept.
fn payload_of(data_ref: &str) -> &str {
    match data_ref.find(";base64,") {
        Some(at) => &data_ref[at + 8..],
        None => data_ref.strip_prefix("data:").unwrap_or(data_ref),
    }
}

/// A size a person reads as a size: whole units, the way a row's own summary says it.
fn said_bytes(bytes: u64) -> String {
    const KI: u64 = 1024;
    if bytes >= KI * KI {
        format!("{} MiB", bytes / (KI * KI))
    } else if bytes >= KI {
        format!("{} KiB", bytes / KI)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> PathBuf {
        PathBuf::from("/work/tree")
    }

    #[test]
    fn an_id_is_a_hash_not_a_path_and_is_another_sessions_too() {
        let one = id("s-one", "call_1", "0");
        let other = id("s-two", "call_1", "0");
        assert!(one.starts_with("m-"), "{one}");
        assert_eq!(one.len(), 26, "{one}");
        assert!(!one.contains('/') && !one.contains('\\'), "{one}");
        assert_ne!(one, other, "one id resolved in two sessions");
        assert_eq!(one, id("s-one", "call_1", "0"), "the route re-derives it");
        assert_ne!(one, id("s-one", "call_2", "0"), "one call is not another");
    }

    #[test]
    fn the_row_media_wins_over_the_named_file_and_says_its_kind() {
        let media = Media::of("shot.png", &letibot_transcript::testing::png(8, 8)).unwrap();
        let items = items(
            "s-one",
            "call_1",
            r#"{"path":"shot.png"}"#,
            &workspace(),
            Some(&media),
        );
        assert_eq!(items.len(), 1, "one picture, one item: {items:?}");
        assert_eq!(items[0].kind, "image");
        assert_eq!(items[0].mime, "image/png");
        assert_eq!(items[0].name, "shot.png");
        assert_eq!(items[0].bytes, Some(media.bytes as u64));
        assert_eq!((items[0].width, items[0].height), (Some(8), Some(8)));
        assert!(matches!(items[0].source, Source::Inline(_)));
    }

    #[test]
    fn a_document_is_a_file_and_keeps_its_mime() {
        let media = Media::document("memo.pdf", &letibot_transcript::testing::pdf("hi")).unwrap();
        let items = items("s-one", "call_1", "", &workspace(), Some(&media));
        assert_eq!(items[0].kind, "file");
        assert_eq!(items[0].mime, "application/pdf");
        assert_eq!(items[0].name, "media.pdf", "the call named no file");
        assert_eq!((items[0].width, items[0].height), (None, None));
    }

    #[test]
    fn a_named_model_or_video_is_an_item_and_any_other_name_is_not_one() {
        for (args, kind, mime, name) in [
            (
                r#"{"path":"out/cube.stl"}"#,
                "model",
                "model/stl",
                "cube.stl",
            ),
            (
                r#"{"file_name":"rig.obj"}"#,
                "model",
                "model/obj",
                "rig.obj",
            ),
            (r#"{"output":"clip.mp4"}"#, "video", "video/mp4", "clip.mp4"),
            (
                r#"{"path":"shot.WEBP"}"#,
                "image",
                "image/webp",
                "shot.WEBP",
            ),
        ] {
            let items = items("s-one", "call_1", args, &workspace(), None);
            assert_eq!(items.len(), 1, "{args}");
            assert_eq!(
                (items[0].kind, items[0].mime.as_str()),
                (kind, mime),
                "{args}"
            );
            assert_eq!(items[0].name, name, "{args}");
            assert!(matches!(&items[0].source, Source::Path(p) if p.ends_with(name)));
        }
        for args in [
            r#"{"path":"notes.txt"}"#,
            r#"{"command":"rm cube.stl"}"#,
            r#"{"topic":"stl"}"#,
            "",
            "not json",
        ] {
            assert!(
                items("s-one", "call_1", args, &workspace(), None).is_empty(),
                "{args} is not a media file"
            );
        }
    }

    #[test]
    fn a_file_the_workspace_holds_is_measured_and_one_it_does_not_is_not() {
        let dir = std::env::temp_dir().join(format!("head-api-media-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("out")).expect("a dir");
        std::fs::write(dir.join("out/cube.stl"), "solid").expect("a file");
        let made = items("s-one", "call_1", r#"{"path":"out/cube.stl"}"#, &dir, None);
        assert_eq!(made[0].bytes, Some(5), "measured against the workspace");
        let gone = items("s-one", "call_1", r#"{"path":"out/other.stl"}"#, &dir, None);
        assert_eq!(gone[0].bytes, None, "absent is not 0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_outside_the_workspace_is_refused_and_one_inside_is_read() {
        let dir = std::env::temp_dir().join(format!("head-api-media-io-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a dir");
        let root = dir.canonicalize().expect("canonical");
        std::fs::write(root.join("cube.stl"), "solid").expect("a file");
        std::fs::write(dir.parent().unwrap().join("outside.stl"), "solid").expect("a file");

        let inside = Item {
            id: id("s", "c", "0"),
            kind: "model",
            mime: "model/stl".into(),
            name: "cube.stl".into(),
            bytes: Some(5),
            width: None,
            height: None,
            source: Source::Path("cube.stl".into()),
            blob: None,
            poster: None,
            duration_ms: None,
            available: true,
        };
        assert_eq!(read(&inside, &root).expect("read"), b"solid");

        for outside in ["../outside.stl", "/etc/passwd"] {
            let item = Item {
                source: Source::Path(outside.into()),
                ..inside.clone()
            };
            let err = read(&item, &root).expect_err("outside is refused");
            assert_eq!(err.status(), (403, "outside_workspace"), "{outside}");
        }
        // A file the fence named that is no longer there is gone, not an error.
        let missing = Item {
            source: Source::Path("gone.stl".into()),
            ..inside.clone()
        };
        assert_eq!(
            read(&missing, &root).err().map(|e| e.status()),
            Some((404, "no_media"))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_over_the_cap_is_a_413_that_names_it() {
        let dir = std::env::temp_dir().join(format!("head-api-media-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a dir");
        let root = dir.canonicalize().expect("canonical");
        let path = root.join("big.stl");
        std::fs::File::create(&path)
            .expect("create")
            .set_len(MAX_MEDIA_BYTES + 1)
            .expect("grow");
        let item = Item {
            id: id("s", "c", "0"),
            kind: "model",
            mime: "model/stl".into(),
            name: "big.stl".into(),
            bytes: None,
            width: None,
            height: None,
            source: Source::Path("big.stl".into()),
            blob: None,
            poster: None,
            duration_ms: None,
            available: true,
        };
        let err = read(&item, &root).expect_err("over the cap");
        assert_eq!(err.status(), (413, "too_large"));
        assert!(err.message().contains("67108864"), "{}", err.message());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_fence_names_the_item_and_carries_no_byte_of_it() {
        let media = Media::of("shot.png", &letibot_transcript::testing::png(8, 8)).unwrap();
        let items = items(
            "s-one",
            "call_1",
            r#"{"path":"shot.png"}"#,
            &workspace(),
            Some(&media),
        );
        let block = block("call_1", &items);
        assert!(block.starts_with("```letibot-media\n"), "{block}");
        assert!(
            block.contains("> media: shot.png - image image/png, 8×8"),
            "{block}"
        );
        assert!(
            !block.contains("base64"),
            "the fence carried bytes inline: {block}"
        );
        let body: Value =
            serde_json::from_str(block.split('\n').nth(1).unwrap_or_default()).expect("json");
        assert_eq!(body["version"], 1);
        assert_eq!(body["call_id"], "call_1");
        assert_eq!(body["items"][0]["id"], id("s-one", "call_1", "0"));
        assert_eq!(body["items"][0]["bytes"], media.bytes as u64);
    }
}
