//! The box's blob store: bytes named by their full SHA-256, one file each under
//! `<root>/<aa>/<id>` with a JSON sidecar `<id>.json` beside it.
//!
//! A put writes under `tmp/` and renames into place, so a reader sees a whole blob or none. Puts
//! take no lock (same id, same bytes); only the collector does, so two passes cannot race. A blob
//! is deleted only when the caller says nothing references it, and its deletion leaves a tombstone
//! a later read reports.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// The store's directory under the data dir: `<data dir>/blobs`.
pub const DIR: &str = "blobs";

/// What the whole box's store may hold before unreferenced blobs are evicted and new writes refused.
pub const DEFAULT_BOX_BUDGET: u64 = 20 * 1024 * 1024 * 1024;

/// What one session may write, counted by the bytes of every put it causes, deduped or not.
pub const DEFAULT_SESSION_QUOTA: u64 = 8 * 1024 * 1024 * 1024;

/// How long an unreferenced blob is kept: a row lands after its blob, so a young blob with no
/// reference is most likely one whose row is still on its way.
pub const DEFAULT_GC_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// The youngest an unreferenced blob may be and still be evicted to get under the budget.
pub const MIN_EVICT_AGE: Duration = Duration::from_secs(10 * 60);

/// One JSON line per deleted blob, so a read of a gone id says when and how big.
pub const TOMBSTONES: &str = "evicted.jsonl";

const GC_LOCK: &str = ".gc.lock";
const TMP: &str = "tmp";
const PART: &str = ".part";
const SIDECAR: &str = ".json";

/// The id of a run of bytes: 64 lowercase hex.
pub fn id_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Whether `s` is spelled as a blob id. Everything that turns an id into a path checks this first,
/// so no id can name a file outside the store.
pub fn is_id(s: &str) -> bool {
    s.len() == 64 && is_lower_hex(s)
}

/// Whether `s` could be the leading part of an id: the 16-hex spill hashes are exactly that.
pub fn is_prefix(s: &str) -> bool {
    (2..=64).contains(&s.len()) && is_lower_hex(s)
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Who caused a blob to be written. Internal facts; never rendered to a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Producer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
}

/// Where the bytes were read from, so a blob still on its way can be fetched again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Source {
    pub host: String,
    pub path: String,
}

/// The sidecar. Written once at the first put and never edited.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub mime: String,
    pub bytes: u64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub producer: Producer,
    pub created_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
}

/// What a writer knows about the bytes beyond the bytes. Anything absent is derived or left out.
#[derive(Debug, Clone, Default)]
pub struct Hints {
    /// Sniffed from the bytes when absent; a name never decides it.
    pub mime: Option<String>,
    pub name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub producer: Producer,
    pub source: Option<Source>,
    pub poster: Option<String>,
}

/// What a deletion left behind.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Tombstone {
    pub id: String,
    pub bytes: u64,
    pub at_ms: i64,
    /// `unreferenced` (past the grace) or `budget` (evicted to get the box under its budget).
    pub why: String,
}

#[derive(Debug)]
pub enum Error {
    /// Not an id, so it names no file here.
    BadId(String),
    NotFound(String),
    /// The store held it once; the tombstone says when it went and why.
    Gone(Tombstone),
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::BadId(s) => write!(f, "`{s}` is not a blob id"),
            Error::NotFound(id) => write!(f, "no blob {id} is held"),
            Error::Gone(t) => write!(
                f,
                "blob {} ({} bytes) was deleted at {} ms: {}",
                t.id, t.bytes, t.at_ms, t.why
            ),
            Error::Io(e) => write!(f, "blob store: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// One put's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub id: String,
    pub meta: Meta,
    /// `false` when the store already held these bytes.
    pub fresh: bool,
}

/// A held blob's size and its sidecar, which may be missing on a blob a crash left half-described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub id: String,
    pub bytes: u64,
    pub meta: Option<Meta>,
}

/// One held blob as the collector sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub bytes: u64,
    /// The last put of these bytes: the sidecar's mtime, else the blob's.
    pub touched: SystemTime,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub blobs: usize,
    pub bytes: u64,
    pub evicted: usize,
}

/// What one collection did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Collected {
    pub unreferenced: Vec<Tombstone>,
    pub budget: Vec<Tombstone>,
    /// Bytes still held after the pass.
    pub held: u64,
    /// Leftover `.part` files of writers that died, removed.
    pub parts: usize,
}

/// When a collection may delete.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub grace: Duration,
    pub budget: Option<u64>,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            grace: DEFAULT_GC_GRACE,
            budget: Some(DEFAULT_BOX_BUDGET),
        }
    }
}

type Clock = Box<dyn Fn() -> SystemTime + Send + Sync>;

static SEQ: AtomicU64 = AtomicU64::new(0);

pub struct Store {
    root: PathBuf,
    clock: Clock,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("root", &self.root).finish()
    }
}

impl Store {
    /// Nothing is created until the first put, so a session that never writes a blob leaves no
    /// directory behind.
    pub fn open(root: impl Into<PathBuf>) -> Self {
        Store {
            root: root.into(),
            clock: Box::new(SystemTime::now),
        }
    }

    /// Ages are read against this clock; a test sets it so grace and order are not left to timing.
    pub fn with_clock(mut self, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the bytes of `id` live. `id` must already be checked with [`is_id`].
    pub fn path(&self, id: &str) -> PathBuf {
        self.root.join(&id[..2]).join(id)
    }

    fn sidecar(&self, id: &str) -> PathBuf {
        self.root.join(&id[..2]).join(format!("{id}{SIDECAR}"))
    }

    fn check(id: &str) -> Result<(), Error> {
        if is_id(id) {
            Ok(())
        } else {
            Err(Error::BadId(id.to_string()))
        }
    }

    fn mkdir(dir: &Path) -> Result<(), Error> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(dir)?;
        Ok(())
    }

    fn tmp_path(&self, id: &str, ext: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        self.root
            .join(TMP)
            .join(format!("{id}.{}.{n}{ext}{PART}", std::process::id()))
    }

    fn new_tmp(&self, id: &str, ext: &str) -> Result<(PathBuf, std::fs::File), Error> {
        use std::os::unix::fs::OpenOptionsExt;
        Self::mkdir(&self.root.join(TMP))?;
        let path = self.tmp_path(id, ext);
        let f = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        Ok((path, f))
    }

    /// Store `bytes`. A second put of the same bytes writes nothing and refreshes the blob's
    /// recency, which is what keeps a just-referenced blob out of the collector's reach.
    pub fn put(&self, bytes: &[u8], hints: Hints) -> Result<Put, Error> {
        let id = id_of(bytes);
        if let Some(put) = self.existing(&id)? {
            return Ok(put);
        }
        let (tmp, mut f) = self.new_tmp(&id, "")?;
        let written = (|| -> std::io::Result<()> {
            f.write_all(bytes)?;
            f.sync_all()
        })();
        drop(f);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        let meta = self.meta_for(bytes.len() as u64, &bytes[..bytes.len().min(SNIFF)], hints);
        self.publish(&id, &tmp, &meta)?;
        Ok(Put {
            id,
            meta,
            fresh: true,
        })
    }

    /// Store a file's bytes, hashing while copying, so a multi-gigabyte file is never in memory.
    pub fn put_file(&self, src: &Path, hints: Hints) -> Result<Put, Error> {
        let mut input = std::fs::File::open(src)?;
        // The id is not known until the copy ends, so the part is named by a placeholder.
        let (tmp, mut out) = self.new_tmp(&"0".repeat(64), "")?;
        let mut hasher = Sha256::new();
        let mut head = Vec::new();
        let mut total = 0u64;
        let copied = (|| -> std::io::Result<()> {
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                if head.len() < SNIFF {
                    let take = (SNIFF - head.len()).min(n);
                    head.extend_from_slice(&buf[..take]);
                }
                out.write_all(&buf[..n])?;
                total += n as u64;
            }
            out.sync_all()
        })();
        drop(out);
        if let Err(e) = copied {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        let id = hex(&hasher.finalize());
        if let Some(put) = self.existing(&id)? {
            let _ = std::fs::remove_file(&tmp);
            return Ok(put);
        }
        let meta = self.meta_for(total, &head, hints);
        self.publish(&id, &tmp, &meta)?;
        Ok(Put {
            id,
            meta,
            fresh: true,
        })
    }

    /// The answer for bytes already held, with their recency refreshed.
    fn existing(&self, id: &str) -> Result<Option<Put>, Error> {
        let path = self.path(id);
        let Ok(on_disk) = std::fs::metadata(&path) else {
            return Ok(None);
        };
        let side = self.sidecar(id);
        let meta = match read_meta(&side) {
            Some(m) => m,
            None => {
                // A crash between the two renames: describe it now rather than leave it bare.
                let mut head = vec![0u8; SNIFF.min(on_disk.len() as usize)];
                let _ = std::fs::File::open(&path).and_then(|f| read_at(&f, &mut head, 0));
                let meta = self.meta_for(on_disk.len(), &head, Hints::default());
                self.write_sidecar(id, &meta)?;
                meta
            }
        };
        if let Ok(f) = std::fs::File::options().append(true).open(&side) {
            let _ = f.set_modified((self.clock)());
        }
        Ok(Some(Put {
            id: id.to_string(),
            meta,
            fresh: false,
        }))
    }

    fn meta_for(&self, bytes: u64, head: &[u8], hints: Hints) -> Meta {
        let mime = hints.mime.unwrap_or_else(|| sniff(head).to_string());
        Meta {
            kind: kind_of(&mime).to_string(),
            mime,
            bytes,
            width: hints.width,
            height: hints.height,
            duration_ms: hints.duration_ms,
            name: hints.name,
            producer: hints.producer,
            created_ms: millis((self.clock)()),
            source: hints.source,
            poster: hints.poster,
        }
    }

    fn write_sidecar(&self, id: &str, meta: &Meta) -> Result<(), Error> {
        let (tmp, mut f) = self.new_tmp(id, SIDECAR)?;
        let text = serde_json::to_vec(meta).map_err(std::io::Error::other)?;
        let done = (|| -> std::io::Result<()> {
            f.write_all(&text)?;
            f.set_modified((self.clock)())?;
            f.sync_all()
        })();
        drop(f);
        if let Err(e) = done {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Self::mkdir(&self.root.join(&id[..2]))?;
        std::fs::rename(&tmp, self.sidecar(id))?;
        Ok(())
    }

    /// Sidecar first, bytes last: when the bytes are visible their description already is.
    fn publish(&self, id: &str, tmp: &Path, meta: &Meta) -> Result<(), Error> {
        let done = self.write_sidecar(id, meta).and_then(|()| {
            std::fs::rename(tmp, self.path(id))?;
            if let Ok(d) = std::fs::File::open(self.root.join(&id[..2])) {
                let _ = d.sync_all();
            }
            Ok(())
        });
        if done.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        done
    }

    /// The size and sidecar of a held blob, or why it is not held.
    pub fn stat(&self, id: &str) -> Result<Stat, Error> {
        Self::check(id)?;
        match std::fs::metadata(self.path(id)) {
            Ok(m) => Ok(Stat {
                id: id.to_string(),
                bytes: m.len(),
                meta: read_meta(&self.sidecar(id)),
            }),
            Err(_) => Err(self.missing(id)),
        }
    }

    fn missing(&self, id: &str) -> Error {
        match self.tombstone(id) {
            Some(t) => Error::Gone(t),
            None => Error::NotFound(id.to_string()),
        }
    }

    /// Up to `len` bytes from `offset`, read in place. A window past the end is empty, not an error.
    pub fn read_range(&self, id: &str, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        Self::check(id)?;
        let f = std::fs::File::open(self.path(id)).map_err(|_| self.missing(id))?;
        let size = f.metadata()?.len();
        if offset >= size || len == 0 {
            return Ok(Vec::new());
        }
        let n = (size - offset).min(len as u64) as usize;
        let mut buf = vec![0u8; n];
        read_at(&f, &mut buf, offset)?;
        Ok(buf)
    }

    /// The whole blob.
    pub fn read(&self, id: &str) -> Result<Vec<u8>, Error> {
        Self::check(id)?;
        std::fs::read(self.path(id)).map_err(|_| self.missing(id))
    }

    /// The one held id starting with `prefix`, for a legacy 16-hex spill hash that is the first
    /// 16 hex of the same SHA-256. `None` when none or more than one match.
    pub fn resolve(&self, prefix: &str) -> Option<String> {
        if is_id(prefix) {
            return self.path(prefix).exists().then(|| prefix.to_string());
        }
        if !is_prefix(prefix) {
            return None;
        }
        let mut found = None;
        for e in std::fs::read_dir(self.root.join(&prefix[..2]))
            .ok()?
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_id(&name) && name.starts_with(prefix) {
                if found.is_some() {
                    return None;
                }
                found = Some(name);
            }
        }
        found
    }

    /// The last deletion of `id`, if it was ever deleted.
    pub fn tombstone(&self, id: &str) -> Option<Tombstone> {
        tombstones(&self.root).into_iter().rfind(|t| t.id == id)
    }

    /// Every held blob, read from the directory alone.
    pub fn list(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        let Ok(top) = std::fs::read_dir(&self.root) else {
            return out;
        };
        for shard in top.flatten() {
            let name = shard.file_name().to_string_lossy().into_owned();
            if name.len() != 2 || !is_lower_hex(&name) {
                continue;
            }
            let Ok(files) = std::fs::read_dir(shard.path()) else {
                continue;
            };
            for f in files.flatten() {
                let id = f.file_name().to_string_lossy().into_owned();
                if !is_id(&id) {
                    continue;
                }
                let Ok(m) = f.metadata() else { continue };
                let touched = std::fs::metadata(self.sidecar(&id))
                    .and_then(|s| s.modified())
                    .or_else(|_| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                out.push(Entry {
                    id,
                    bytes: m.len(),
                    touched,
                });
            }
        }
        out
    }

    pub fn usage(&self) -> Usage {
        let all = self.list();
        Usage {
            blobs: all.len(),
            bytes: all.iter().map(|e| e.bytes).sum(),
            evicted: tombstones(&self.root).len(),
        }
    }

    /// Delete what nothing references: past the grace, then, while the store is over its budget,
    /// the least recently put of the rest down to [`MIN_EVICT_AGE`]. `live` is the caller's roots;
    /// a blob it names is never deleted.
    pub fn collect(&self, live: &dyn Fn(&str) -> bool, policy: Policy) -> Result<Collected, Error> {
        Self::mkdir(&self.root)?;
        let _lock = self.lock()?;
        let now = (self.clock)();
        let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();
        let mut out = Collected {
            parts: self.sweep_parts(now, policy.grace),
            ..Collected::default()
        };
        let mut all = self.list();
        let mut stones = Vec::new();
        all.retain(|e| {
            if live(&e.id) || age(e.touched) < policy.grace {
                return true;
            }
            match self.delete(e, now, "unreferenced") {
                Some(t) => {
                    out.unreferenced.push(t.clone());
                    stones.push(t);
                    false
                }
                None => true,
            }
        });
        let mut held: u64 = all.iter().map(|e| e.bytes).sum();
        if let Some(budget) = policy.budget
            && held > budget
        {
            let mut cands: Vec<&Entry> = all
                .iter()
                .filter(|e| !live(&e.id) && age(e.touched) >= MIN_EVICT_AGE)
                .collect();
            cands.sort_by(|a, b| a.touched.cmp(&b.touched).then_with(|| a.id.cmp(&b.id)));
            for e in cands {
                if held <= budget {
                    break;
                }
                if let Some(t) = self.delete(e, now, "budget") {
                    held -= e.bytes;
                    out.budget.push(t.clone());
                    stones.push(t);
                }
            }
        }
        self.sweep_bare_sidecars(now, policy.grace);
        out.held = held;
        self.append_tombstones(&stones)?;
        Ok(out)
    }

    fn delete(&self, e: &Entry, now: SystemTime, why: &str) -> Option<Tombstone> {
        std::fs::remove_file(self.path(&e.id)).ok()?;
        let _ = std::fs::remove_file(self.sidecar(&e.id));
        Some(Tombstone {
            id: e.id.clone(),
            bytes: e.bytes,
            at_ms: millis(now),
            why: why.to_string(),
        })
    }

    /// A writer that died leaves its `.part`; past the grace nobody is still writing it.
    fn sweep_parts(&self, now: SystemTime, grace: Duration) -> usize {
        let Ok(rd) = std::fs::read_dir(self.root.join(TMP)) else {
            return 0;
        };
        let mut n = 0;
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| now.duration_since(t).unwrap_or_default() >= grace)
                .unwrap_or(false);
            if old && std::fs::remove_file(e.path()).is_ok() {
                n += 1;
            }
        }
        n
    }

    /// A sidecar whose bytes never landed.
    fn sweep_bare_sidecars(&self, now: SystemTime, grace: Duration) {
        let Ok(top) = std::fs::read_dir(&self.root) else {
            return;
        };
        for shard in top.flatten() {
            let Ok(files) = std::fs::read_dir(shard.path()) else {
                continue;
            };
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                let Some(id) = name.strip_suffix(SIDECAR).filter(|i| is_id(i)) else {
                    continue;
                };
                let old = f
                    .metadata()
                    .and_then(|m| m.modified())
                    .map(|t| now.duration_since(t).unwrap_or_default() >= grace)
                    .unwrap_or(false);
                if old && !self.path(id).exists() {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
    }

    fn append_tombstones(&self, stones: &[Tombstone]) -> Result<(), Error> {
        if stones.is_empty() {
            return Ok(());
        }
        let mut text = String::new();
        for t in stones {
            text.push_str(&serde_json::to_string(t).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        let mut f = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.root.join(TOMBSTONES))?;
        f.write_all(text.as_bytes())?;
        Ok(())
    }

    fn lock(&self) -> Result<std::fs::File, Error> {
        use std::os::fd::AsRawFd;
        let f = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(GC_LOCK))?;
        // SAFETY: flock on an fd this function owns; released when the file drops.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(f)
    }
}

const SNIFF: usize = 64;

fn read_at(f: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, offset)
}

fn read_meta(path: &Path) -> Option<Meta> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn tombstones(root: &Path) -> Vec<Tombstone> {
    let Ok(text) = std::fs::read_to_string(root.join(TOMBSTONES)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn millis(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The mime the first bytes name. Text is anything that decodes as UTF-8 with no NUL.
pub fn sniff(b: &[u8]) -> &'static str {
    if b.starts_with(b"%PDF-") {
        return "application/pdf";
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if b.starts_with(b"\xff\xd8\xff") {
        return "image/jpeg";
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        return "image/webp";
    }
    if b.len() >= 8 && &b[4..8] == b"ftyp" {
        return "video/mp4";
    }
    if b.starts_with(b"\x1a\x45\xdf\xa3") {
        return "video/webm";
    }
    if b.starts_with(b"OggS") {
        return "audio/ogg";
    }
    if b.starts_with(b"fLaC") {
        return "audio/flac";
    }
    if b.starts_with(b"glTF") {
        return "model/gltf-binary";
    }
    if b.starts_with(b"PK\x03\x04") {
        return "application/zip";
    }
    if b.starts_with(b"\x1f\x8b") {
        return "application/gzip";
    }
    if !b.contains(&0) && utf8_prefix(b) {
        return "text/plain";
    }
    "application/octet-stream"
}

/// Valid UTF-8, allowing a character cut at the end of a sniffed prefix.
fn utf8_prefix(b: &[u8]) -> bool {
    match std::str::from_utf8(b) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && b.len() - e.valid_up_to() < 4,
    }
}

/// The ref kind a mime belongs to.
pub fn kind_of(mime: &str) -> &'static str {
    match mime.split('/').next().unwrap_or("") {
        "text" => "text",
        "image" => "image",
        "video" => "video",
        "audio" => "audio",
        "model" => "model",
        _ if mime == "application/pdf" => "document",
        _ => "file",
    }
}

#[cfg(test)]
mod tests;
