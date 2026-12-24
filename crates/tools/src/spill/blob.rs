//! The spill store backed by the box's blob store. New spills and evicted bodies are blobs named
//! by their 64-hex id; a 16-hex hash from an older row is read from the project's spill directory,
//! else from the blob a `letibot blobs migrate` made of it (the same SHA-256's head).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use letibot_blob::{Hints, Producer, Store};
use letibot_transcript::blob::{is_blob_id, is_legacy_spill_hash};

use super::{DirStore, SpillEntry, SpillError, SpillStore, Tombstone};

pub struct BlobSpill {
    store: Store,
    legacy: Option<DirStore>,
    session: Option<String>,
    quota: u64,
    budget: u64,
    charged: AtomicU64,
    /// What this store wrote, newest last: a miss lists these, never the whole box's ids.
    held: Mutex<Vec<SpillEntry>>,
}

impl std::fmt::Debug for BlobSpill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobSpill")
            .field("store", &self.store)
            .field("legacy", &self.legacy)
            .field("session", &self.session)
            .finish()
    }
}

impl BlobSpill {
    pub fn new(store: Store) -> Self {
        BlobSpill {
            store,
            legacy: None,
            session: None,
            quota: letibot_blob::DEFAULT_SESSION_QUOTA,
            budget: letibot_blob::DEFAULT_BOX_BUDGET,
            charged: AtomicU64::new(0),
            held: Mutex::new(Vec::new()),
        }
    }

    /// The project's spill directory, read for a 16-hex hash and never written.
    pub fn with_legacy(mut self, legacy: DirStore) -> Self {
        self.legacy = Some(legacy);
        self
    }

    pub fn with_session(mut self, session: &str) -> Self {
        self.session = Some(session.to_string());
        self
    }

    pub fn with_quota(mut self, bytes: u64) -> Self {
        self.quota = bytes;
        self
    }

    pub fn with_budget(mut self, bytes: u64) -> Self {
        self.budget = bytes;
        self
    }

    pub fn blobs(&self) -> &Store {
        &self.store
    }

    fn refuse(&self, why: String) -> SpillError {
        SpillError::Io(std::io::Error::other(why))
    }

    fn gone(t: letibot_blob::Tombstone) -> SpillError {
        let why = match t.why.as_str() {
            "budget" => "the box's blob store went over its budget and nothing referenced it",
            _ => "nothing referenced it past the collector's grace",
        };
        SpillError::Evicted(Tombstone {
            hash: t.id,
            bytes: t.bytes,
            at_ms: t.at_ms,
            why: Some(why.to_string()),
        })
    }

    fn read_blob(
        &self,
        id: &str,
        range: Option<std::ops::Range<usize>>,
    ) -> Result<Vec<u8>, SpillError> {
        let (offset, len) = match range {
            None => (0, usize::MAX),
            Some(r) => (r.start, r.end.saturating_sub(r.start)),
        };
        self.store
            .read_range(id, offset as u64, len)
            .map_err(|e| match e {
                letibot_blob::Error::Gone(t) => Self::gone(t),
                letibot_blob::Error::Io(e) => SpillError::Io(e),
                _ => SpillError::NotFound(id.to_string()),
            })
    }
}

impl SpillStore for BlobSpill {
    /// Refused, before anything is written, past the session's quota or the box's budget; the
    /// caller then bounds the row without a pointer rather than losing it.
    fn put(&self, tool: &str, bytes: &[u8]) -> Result<String, SpillError> {
        let n = bytes.len() as u64;
        let charged = self.charged.load(Ordering::Relaxed);
        if charged.saturating_add(n) > self.quota {
            return Err(self.refuse(format!(
                "this session has written {charged} bytes of blobs and its quota is {}",
                self.quota
            )));
        }
        let id = letibot_blob::id_of(bytes);
        if self.store.stat(&id).is_err() {
            let used = self.store.usage().bytes;
            if used.saturating_add(n) > self.budget {
                return Err(self.refuse(format!(
                    "the box's blob store holds {used} bytes and its budget is {}",
                    self.budget
                )));
            }
        }
        let hints = Hints {
            // A PDF can be all ASCII: the magic wins over "it decodes".
            mime: (letibot_blob::sniff(&bytes[..bytes.len().min(64)]) == "text/plain"
                && std::str::from_utf8(bytes).is_ok())
            .then(|| "text/plain".to_string()),
            producer: Producer {
                tool: Some(tool.to_string()),
                session: self.session.clone(),
                call_id: None,
            },
            ..Hints::default()
        };
        let put = self.store.put(bytes, hints).map_err(|e| match e {
            letibot_blob::Error::Io(e) => SpillError::Io(e),
            e => self.refuse(e.to_string()),
        })?;
        self.charged.fetch_add(n, Ordering::Relaxed);
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|e| e.hash != put.id);
        held.push(SpillEntry {
            hash: put.id.clone(),
            tool: tool.to_string(),
            bytes: bytes.len(),
        });
        Ok(put.id)
    }

    fn get(
        &self,
        hash: &str,
        range: Option<std::ops::Range<usize>>,
    ) -> Result<Vec<u8>, SpillError> {
        if is_blob_id(hash) {
            return self.read_blob(hash, range);
        }
        if !is_legacy_spill_hash(hash) {
            return Err(SpillError::NotFound(hash.to_string()));
        }
        let legacy = match &self.legacy {
            Some(l) => l.get(hash, range.clone()),
            None => Err(SpillError::NotFound(hash.to_string())),
        };
        match legacy {
            Ok(bytes) => Ok(bytes),
            Err(e) => match self.store.resolve(hash) {
                Some(id) => self.read_blob(&id, range),
                None => Err(e),
            },
        }
    }

    fn list(&self) -> Vec<SpillEntry> {
        let mut out: Vec<SpillEntry> = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .cloned()
            .collect();
        if let Some(l) = &self.legacy {
            out.extend(l.list());
        }
        out
    }

    fn size(&self, hash: &str) -> Option<usize> {
        let stat = |id: &str| self.store.stat(id).ok().map(|s| s.bytes as usize);
        if is_blob_id(hash) {
            return stat(hash);
        }
        self.legacy
            .as_ref()
            .and_then(|l| l.size(hash))
            .or_else(|| stat(&self.store.resolve(hash)?))
    }
}

/// What `letibot blobs migrate` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Migrated {
    pub files: usize,
    pub bytes: u64,
    /// Already in the blob store.
    pub present: usize,
    pub removed: usize,
    pub failed: Vec<(std::path::PathBuf, String)>,
}

/// Hash every spill file under `spills` (project directories and older per-session ones) into the
/// blob store. No row is rewritten: a 16-hex hash still reads, from the old file or from its blob.
/// With `remove`, an old file goes only once its blob re-hashes to the same id.
pub fn migrate(spills: &std::path::Path, store: &Store, remove: bool) -> Migrated {
    let mut out = Migrated::default();
    let mut dirs = Vec::new();
    let mut roots = vec![spills.to_path_buf()];
    roots.extend(super::recorded_roots(spills));
    for root in roots {
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        dirs.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let hash = name.strip_suffix(".out").unwrap_or(&name);
            if !is_legacy_spill_hash(hash) || !e.path().is_file() {
                continue;
            }
            let path = e.path();
            match migrate_one(&path, hash, store, remove) {
                Ok((bytes, fresh, gone)) => {
                    out.files += 1;
                    out.bytes += bytes;
                    out.present += usize::from(!fresh);
                    out.removed += usize::from(gone);
                }
                Err(why) => out.failed.push((path, why)),
            }
        }
    }
    out
}

fn migrate_one(
    path: &std::path::Path,
    hash: &str,
    store: &Store,
    remove: bool,
) -> Result<(u64, bool, bool), String> {
    let put = store
        .put_file(path, Hints::default())
        .map_err(|e| e.to_string())?;
    if !put.id.starts_with(hash) {
        // Bytes that do not hash to their own name: kept where they are and reported.
        return Err(format!("its bytes hash to {}, not {hash}", put.id));
    }
    if !remove {
        return Ok((put.meta.bytes, put.fresh, false));
    }
    let back = store.read(&put.id).map_err(|e| e.to_string())?;
    if letibot_blob::id_of(&back) != put.id {
        return Err("the stored blob did not re-hash to its id".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok((put.meta.bytes, put.fresh, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tempdir::TempDir;

    fn store(root: &std::path::Path) -> Store {
        Store::open(root.join(letibot_blob::DIR))
    }

    #[test]
    fn a_spill_is_a_blob_named_by_its_full_hash() {
        let dir = TempDir::new();
        let s = BlobSpill::new(store(dir.path())).with_session("s-1");
        let body = "line\n".repeat(20_000);
        let id = s.put("grep", body.as_bytes()).unwrap();
        assert_eq!(id, letibot_blob::id_of(body.as_bytes()));
        assert_eq!(s.get(&id, Some(5..10)).unwrap(), b"line\n");
        assert_eq!(s.size(&id), Some(body.len()));
        assert_eq!(s.list()[0].hash, id);
        let meta = s.blobs().stat(&id).unwrap().meta.unwrap();
        assert_eq!(meta.producer.tool.as_deref(), Some("grep"));
        assert_eq!(meta.producer.session.as_deref(), Some("s-1"));
    }

    /// A row written before the blob store names a 16-hex hash in the project's spill directory.
    #[test]
    fn a_legacy_spill_still_reads_and_survives_its_migration() {
        let dir = TempDir::new();
        let spills = dir.path().join(super::super::SPILLS_DIR);
        let old = DirStore::for_project(&spills, "letibot-0123456789ab", None);
        let body = b"an old spilled output\n".repeat(100);
        let hash = old.put("read", &body).unwrap();
        assert_eq!(hash.len(), 16);
        let s = BlobSpill::new(store(dir.path())).with_legacy(DirStore::for_project(
            &spills,
            "letibot-0123456789ab",
            None,
        ));
        assert_eq!(s.get(&hash, Some(0..6)).unwrap(), b"an old");
        assert_eq!(s.size(&hash), Some(body.len()));

        let done = migrate(&spills, s.blobs(), true);
        assert_eq!((done.files, done.removed), (1, 1), "{:?}", done.failed);
        assert!(!spills.join("letibot-0123456789ab").join(&hash).exists());
        // The old file is gone; the same hash now reads from its blob.
        assert_eq!(s.get(&hash, None).unwrap(), body);
        assert_eq!(s.size(&hash), Some(body.len()));
        // A second run finds nothing left to move.
        assert_eq!(migrate(&spills, s.blobs(), true).files, 0);
    }

    #[test]
    fn a_put_past_the_quota_or_the_budget_is_refused_before_it_is_written() {
        let dir = TempDir::new();
        let s = BlobSpill::new(store(dir.path())).with_quota(100);
        s.put("bash", &[b'a'; 60]).unwrap();
        // A deduped put still counts: the quota is what the session asked to write.
        assert!(s.put("bash", &[b'a'; 60]).is_err());
        assert_eq!(s.blobs().usage().blobs, 1);
        let b = BlobSpill::new(store(dir.path())).with_budget(100);
        assert!(b.put("bash", &[b'b'; 50]).is_err(), "60 held + 50 > 100");
        assert_eq!(b.blobs().usage().blobs, 1);
        // Bytes the box already holds cost the box nothing.
        assert!(b.put("bash", &[b'a'; 60]).is_ok());
    }

    #[test]
    fn a_collected_blob_says_when_and_why() {
        let dir = TempDir::new();
        let s = BlobSpill::new(store(dir.path()));
        let id = s.put("read", b"soon gone").unwrap();
        let later = std::time::SystemTime::now() + letibot_blob::DEFAULT_GC_GRACE * 2;
        let collector = store(dir.path()).with_clock(move || later);
        collector
            .collect(&|_| false, letibot_blob::Policy::default())
            .unwrap();
        let Err(SpillError::Evicted(t)) = s.get(&id, None) else {
            panic!("a collected blob is not a plain miss");
        };
        assert!(t.said().contains("was deleted on"), "{}", t.said());
        assert!(t.said().contains("nothing referenced it"), "{}", t.said());
    }
}
