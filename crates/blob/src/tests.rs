use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use super::*;

struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-blob-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A store whose clock the test moves, in seconds.
fn clocked(root: &Path) -> (Store, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(1_800_000_000));
    let c = now.clone();
    let store = Store::open(root.join(DIR))
        .with_clock(move || UNIX_EPOCH + Duration::from_secs(c.load(Ordering::Relaxed) as u64));
    (store, now)
}

#[test]
fn layout_is_two_hex_shard_then_id_with_a_sidecar() {
    let t = Tmp::new();
    let store = Store::open(t.0.join(DIR));
    let put = store.put(b"hello blob\n", Hints::default()).unwrap();
    assert_eq!(put.id, id_of(b"hello blob\n"));
    assert!(is_id(&put.id));
    let shard = t.0.join(DIR).join(&put.id[..2]);
    assert_eq!(std::fs::read(shard.join(&put.id)).unwrap(), b"hello blob\n");
    let meta: Meta =
        serde_json::from_slice(&std::fs::read(shard.join(format!("{}.json", put.id))).unwrap())
            .unwrap();
    assert_eq!(meta.mime, "text/plain");
    assert_eq!(meta.kind, "text");
    assert_eq!(meta.bytes, 11);
    assert_eq!(store.stat(&put.id).unwrap().meta, Some(meta));
    // Nothing is left in the scratch directory after a put.
    assert_eq!(
        std::fs::read_dir(t.0.join(DIR).join(TMP)).unwrap().count(),
        0
    );
    let png = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0u8; 32]].concat();
    let p = store.put(&png, Hints::default()).unwrap();
    assert_eq!(
        (p.meta.mime.as_str(), p.meta.kind.as_str()),
        ("image/png", "image")
    );
}

#[test]
fn the_same_bytes_twice_are_one_blob() {
    let t = Tmp::new();
    let (store, now) = clocked(&t.0);
    let a = store.put(b"same", Hints::default()).unwrap();
    now.fetch_add(60, Ordering::Relaxed);
    let b = store.put(b"same", Hints::default()).unwrap();
    assert!(a.fresh && !b.fresh);
    assert_eq!(a.id, b.id);
    assert_eq!(store.usage().blobs, 1);
    // The second put refreshed the recency, not the creation time.
    assert_eq!(a.meta.created_ms, b.meta.created_ms);
    let e = &store.list()[0];
    assert_eq!(
        e.touched,
        UNIX_EPOCH + Duration::from_secs(now.load(Ordering::Relaxed) as u64)
    );
    // A file put of the same bytes lands on the same id.
    let f = t.0.join("same.txt");
    std::fs::write(&f, b"same").unwrap();
    assert_eq!(store.put_file(&f, Hints::default()).unwrap().id, a.id);
    assert_eq!(store.usage().blobs, 1);
}

#[test]
fn a_partial_write_is_never_visible() {
    let t = Tmp::new();
    let (store, now) = clocked(&t.0);
    let bytes = b"the whole of it".to_vec();
    let id = id_of(&bytes);
    // A writer that died mid-put: its part is in tmp/, half written, and nowhere else.
    std::fs::create_dir_all(t.0.join(DIR).join(TMP)).unwrap();
    let part = t.0.join(DIR).join(TMP).join(format!("{id}.1.0.part"));
    std::fs::write(&part, &bytes[..5]).unwrap();
    assert!(matches!(store.stat(&id), Err(Error::NotFound(_))));
    assert!(matches!(
        store.read_range(&id, 0, 5),
        Err(Error::NotFound(_))
    ));
    assert!(store.list().is_empty());
    assert_eq!(store.resolve(&id[..16]), None);
    // A put of the same bytes is unaffected by the leftover and lands whole.
    let put = store.put(&bytes, Hints::default()).unwrap();
    assert_eq!(store.read(&put.id).unwrap(), bytes);
    // The leftover goes once nobody can still be writing it.
    now.fetch_add(DEFAULT_GC_GRACE.as_secs() as i64 + 1, Ordering::Relaxed);
    let done = store.collect(&|_| true, Policy::default()).unwrap();
    assert_eq!(done.parts, 1);
    assert!(!part.exists());
    assert_eq!(store.read(&put.id).unwrap(), bytes);
}

#[test]
fn a_range_read_is_clamped_at_every_edge() {
    let t = Tmp::new();
    let store = Store::open(t.0.join(DIR));
    let bytes: Vec<u8> = (0..=255u8).collect();
    let id = store.put(&bytes, Hints::default()).unwrap().id;
    assert_eq!(store.read_range(&id, 0, 0).unwrap(), b"");
    assert_eq!(store.read_range(&id, 0, 1).unwrap(), [0]);
    assert_eq!(store.read_range(&id, 255, 10).unwrap(), [255]);
    assert_eq!(
        store.read_range(&id, 250, 6).unwrap(),
        (250..=255).collect::<Vec<u8>>()
    );
    assert_eq!(store.read_range(&id, 256, 10).unwrap(), b"");
    assert_eq!(store.read_range(&id, u64::MAX, usize::MAX).unwrap(), b"");
    assert_eq!(store.read_range(&id, 0, usize::MAX).unwrap(), bytes);
    assert_eq!(store.read_range(&id, 100, 3).unwrap(), [100, 101, 102]);
    // An id that is not one never becomes a path.
    assert!(matches!(
        store.read_range("../etc", 0, 1),
        Err(Error::BadId(_))
    ));
    assert!(matches!(
        store.stat(&id.to_uppercase()),
        Err(Error::BadId(_))
    ));
    // A 16-hex spill hash is the head of the same SHA-256.
    assert_eq!(store.resolve(&id[..16]), Some(id.clone()));
    assert_eq!(store.resolve("zz"), None);
}

#[test]
fn a_deleted_blob_reads_back_as_its_tombstone() {
    let t = Tmp::new();
    let (store, now) = clocked(&t.0);
    let id = store.put(b"short-lived", Hints::default()).unwrap().id;
    // Inside the grace nothing goes, referenced or not.
    let none = store.collect(&|_| false, Policy::default()).unwrap();
    assert!(none.unreferenced.is_empty());
    now.fetch_add(DEFAULT_GC_GRACE.as_secs() as i64, Ordering::Relaxed);
    let done = store.collect(&|_| false, Policy::default()).unwrap();
    assert_eq!(done.unreferenced.len(), 1);
    let Err(Error::Gone(t)) = store.read_range(&id, 0, 4) else {
        panic!("a deleted blob is not a miss");
    };
    assert_eq!(
        (t.id.as_str(), t.bytes, t.why.as_str()),
        (id.as_str(), 11, "unreferenced")
    );
    assert!(matches!(store.stat(&id), Err(Error::Gone(_))));
    assert_eq!(store.usage().evicted, 1);
    // Put again, it is held again and the tombstone no longer answers.
    store.put(b"short-lived", Hints::default()).unwrap();
    assert_eq!(store.stat(&id).unwrap().bytes, 11);
}

#[test]
fn eviction_never_touches_a_referenced_blob() {
    let t = Tmp::new();
    let (store, now) = clocked(&t.0);
    let mut ids = Vec::new();
    for i in 0..6u8 {
        ids.push(store.put(&[i; 1000], Hints::default()).unwrap().id);
        now.fetch_add(MIN_EVICT_AGE.as_secs() as i64, Ordering::Relaxed);
    }
    // The oldest two and the newest are referenced; the budget would need every byte gone.
    let live: Vec<String> = vec![ids[0].clone(), ids[1].clone(), ids[5].clone()];
    let is_live = |id: &str| live.iter().any(|l| l == id);
    let done = store
        .collect(
            &is_live,
            Policy {
                grace: DEFAULT_GC_GRACE,
                budget: Some(0),
            },
        )
        .unwrap();
    // Unreferenced and older than the minimum age: 2, 3, 4, oldest first. 5 is referenced.
    let gone: Vec<&str> = done.budget.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(gone, [ids[2].as_str(), ids[3].as_str(), ids[4].as_str()]);
    assert!(done.budget.iter().all(|t| t.why == "budget"));
    for id in &live {
        assert_eq!(
            store.read(id).unwrap().len(),
            1000,
            "a referenced blob stays"
        );
    }
    assert_eq!(done.held, 3000);
    // A blob younger than the minimum age is not evicted even unreferenced.
    let young = store.put(b"just written", Hints::default()).unwrap().id;
    let again = store
        .collect(
            &is_live,
            Policy {
                grace: DEFAULT_GC_GRACE,
                budget: Some(0),
            },
        )
        .unwrap();
    assert!(again.budget.is_empty());
    assert!(store.stat(&young).is_ok());
}

#[test]
fn a_file_put_streams_and_sniffs_its_head() {
    let t = Tmp::new();
    let store = Store::open(t.0.join(DIR));
    let src = t.0.join("big.bin");
    let mut bytes = b"%PDF-1.7\n".to_vec();
    bytes.resize(3 << 20, 7);
    std::fs::write(&src, &bytes).unwrap();
    let put = store.put_file(&src, Hints::default()).unwrap();
    assert_eq!(put.id, id_of(&bytes));
    assert_eq!(put.meta.mime, "application/pdf");
    assert_eq!(put.meta.kind, "document");
    assert_eq!(put.meta.bytes, bytes.len() as u64);
    assert_eq!(store.read_range(&put.id, 1 << 20, 4).unwrap(), [7, 7, 7, 7]);
}
