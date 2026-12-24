//! Spills on the box's blob store: a giant output leaves a bounded row whose pointer is a blob id,
//! the whole of it reads back a window at a time, an older row's 16-hex hash still reads, and a
//! body the collector took says so.

use std::sync::Arc;

use letibot_blob::{DEFAULT_GC_GRACE, Policy, Store};
use letibot_tools::backend::tempdir::TempDir;
use letibot_tools::recall::{Evicted, Recall};
use letibot_tools::runtime::{Invocation, InvokeCtx, Tool, ToolRuntime};
use letibot_tools::schema::{Access, ToolSchema};
use letibot_tools::spill::{
    BlobSpill, DirStore, OutputCap, SPILLS_DIR, SpillStore, Spiller, admit,
};
use letibot_tools::testing::harness_with_spiller;
use letibot_transcript::seam::Seam;
use serde_json::Value;

struct Flood(String);

impl Tool for Flood {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "flood",
            "Return a large fixed text.",
            serde_json::json!({"type": "object", "properties": {}}),
            Access::Read,
        )
    }
    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, _args: &Value) -> Invocation {
        Invocation::ok(self.0.clone())
    }
}

fn blobs(dir: &TempDir) -> Store {
    Store::open(dir.path().join(letibot_blob::DIR))
}

/// The measured case: 16.5 MB of grep output. The row keeps its inline window and a pointer; what
/// the pointer and the row's own fields add is under 1 KB, and the whole output reads back.
#[test]
fn a_16_5_mb_output_leaves_a_bounded_row_and_reads_back_in_windows() {
    let dir = TempDir::new();
    let mut full = String::new();
    let mut i = 0;
    while full.len() < 16_500_000 {
        full.push_str(&format!("src/f{i}.rs:{i}: let matched = {i};\n"));
        i += 1;
    }
    let mut h = harness_with_spiller(Spiller::new(
        Box::new(OutputCap::default()),
        Box::new(BlobSpill::new(blobs(&dir))),
    ));
    h.rt.registry
        .register(Box::new(Flood(full.clone())))
        .unwrap();
    let r = h.call("flood", "{}");
    let spill = r.spill.clone().expect("16.5 MB over the cap spills");
    assert!(letibot_blob::is_id(&spill.hash), "{}", spill.hash);

    // The row as the ledger stores it, through the admit seam every append path takes.
    let item = ToolRuntime::transcript_item(&r);
    let letibot_transcript::TranscriptItem::ToolResult { payload, .. } = &item else {
        panic!("a tool result row");
    };
    let cap = letibot_transcript::stored::cap_for("flood");
    let admitted = admit(payload, None, "flood", cap, &*h.rt.spiller.store);
    assert_eq!(admitted.payload, *payload, "already bounded by the runtime");
    let row = serde_json::to_string(&item).unwrap();
    let seam = r
        .payload
        .lines()
        .find_map(Seam::parse)
        .expect("one seam line");
    // Everything the row holds besides its head and tail, both as the store spells them.
    let window = serde_json::to_string(&payload.replace(&seam.render(), "")).unwrap();
    let pointer = row.len() - window.len();
    assert!(pointer < 1024, "the row adds {pointer} bytes to its window");
    assert!(spill.inline_bytes <= letibot_transcript::stored::DEFAULT_INLINE_BYTES);
    assert!(row.len() <= cap + 1024, "{} bytes", row.len());
    assert!(seam.render().len() < 1024);
    let refs = letibot_transcript::blob::refs_in("flood", &r.payload);
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].id, spill.hash);
    assert_eq!(refs[0].bytes, full.len() as u64);
    assert!(serde_json::to_string(&refs[0]).unwrap().len() < 1024);

    // The whole output, a window at a time from the blob the seam names; no window spills again.
    let mut back = String::new();
    let mut calls = 0;
    while back.len() < full.len() {
        let part = h.call(
            "read_blob",
            &format!(r#"{{"id":"{}","offset":{}}}"#, seam.hash, back.len()),
        );
        assert!(part.spill.is_none(), "a window never spills");
        assert!(!part.payload.is_empty());
        assert!(part.payload.len() <= letibot_transcript::stored::DEFAULT_INLINE_BYTES);
        back.push_str(&part.payload);
        calls += 1;
    }
    assert!(calls > 300, "{calls} windows");
    assert!(back == full, "the windows reassemble the output");
    assert_eq!(&full[..seam.offset], &r.payload[..seam.offset]);
}

/// A row written before the blob store names a 16-hex hash in the project's spill directory: it
/// reads by the new name and the old one, before and after `letibot blobs migrate --remove`.
#[test]
fn a_legacy_spill_is_still_readable() {
    let dir = TempDir::new();
    let spills = dir.path().join(SPILLS_DIR);
    let body: String = (0..3_000).map(|i| format!("old line {i}\n")).collect();
    let hash = DirStore::for_project(&spills, "letibot-0123456789ab", None)
        .put("read", body.as_bytes())
        .unwrap();
    assert_eq!(hash.len(), 16);
    let store = || {
        BlobSpill::new(blobs(&dir)).with_legacy(DirStore::for_project(
            &spills,
            "letibot-0123456789ab",
            None,
        ))
    };
    let mut h = harness_with_spiller(Spiller::new(
        Box::new(OutputCap::default()),
        Box::new(store()),
    ));
    let new = h.call("read_blob", &format!(r#"{{"id":"{hash}","length":15}}"#));
    assert_eq!(new.payload, "old line 0\nold ", "{}", new.render());
    let old = h.call("read_spill", &format!(r#"{{"hash":"{hash}","length":15}}"#));
    assert_eq!(old.payload, "old line 0\nold ", "{}", old.render());

    let done = letibot_tools::spill::migrate(&spills, &blobs(&dir), true);
    assert_eq!((done.files, done.removed), (1, 1), "{:?}", done.failed);
    let after = h.call(
        "read_blob",
        &format!(r#"{{"id":"{hash}","offset":11,"length":10}}"#),
    );
    assert_eq!(after.payload, "old line 1", "{}", after.render());
}

/// A body a compaction evicted into the blob store and the collector later took: `recall` says
/// it was deleted, when, how big and why, rather than a plain miss.
#[test]
fn recall_of_a_collected_blob_says_so() {
    let dir = TempDir::new();
    let spill = BlobSpill::new(blobs(&dir));
    let body = "an evicted body\n".repeat(400);
    let id = spill.put("read", body.as_bytes()).unwrap();
    let recall = Recall::new(Some(262_144));
    recall.remember([(
        id.clone(),
        Evicted {
            kind: "read".into(),
            named: "src/a.rs".into(),
            bytes: body.len(),
        },
    )]);
    let mut h = harness_with_spiller(Spiller::new(
        Box::new(OutputCap::default()),
        Box::new(spill),
    ));
    h.rt.recall = Some(Arc::new(recall));
    let r = h.call("recall", &format!(r#"{{"id":"{id}"}}"#));
    assert!(r.is_grounded(), "held before the collection: {}", r.payload);

    let later = std::time::SystemTime::now() + DEFAULT_GC_GRACE * 2;
    let taken = blobs(&dir)
        .with_clock(move || later)
        .collect(&|_| false, Policy::default())
        .unwrap();
    assert_eq!(taken.unreferenced.len(), 1);

    let r = h.call("recall", &format!(r#"{{"id":"{id}"}}"#));
    assert!(!r.is_grounded());
    let said = r.render();
    assert!(said.contains("was evicted"), "{said}");
    assert!(said.contains("was deleted on"), "{said}");
    assert!(said.contains(&format!("{} bytes", body.len())), "{said}");
    assert!(said.contains("nothing referenced it"), "{said}");
}

/// A picture a call read leaves the row as an id: no base64 in the stored JSON, the bytes in the
/// store, and a ref on the row saying what it is.
#[test]
fn an_image_row_has_no_base64() {
    let dir = TempDir::new();
    let store = BlobSpill::new(blobs(&dir)).with_session("s-img");
    let png = letibot_transcript::testing::png(320, 200);
    let media = letibot_transcript::media::Media::of("shot.png", &png).unwrap();
    let admitted = admit("read shot.png", Some(&media), "read", 50 * 1024, &store);
    let m = admitted.media.expect("the picture stays on the row");
    assert!(m.data_ref.is_empty(), "base64 left on the row");
    let id = m.blob.clone().expect("named by blob id");
    assert_eq!(id, letibot_blob::id_of(&png));
    assert_eq!(blobs(&dir).read(&id).unwrap(), png);
    let r = &admitted.blobs[0];
    assert_eq!((r.kind.as_str(), r.mime.as_str()), ("image", "image/png"));
    assert_eq!(
        (r.width, r.height, r.bytes),
        (Some(320), Some(200), png.len() as u64)
    );
    assert!(!r.alt.is_empty());
    let row = serde_json::to_string(&m).unwrap();
    assert!(row.len() < 400, "{row}");

    // A store that is not the blob store keeps the bytes where they were.
    let mem = letibot_tools::spill::MemoryStore::new();
    let kept = admit("read shot.png", Some(&media), "read", 50 * 1024, &mem);
    assert_eq!(kept.media.as_ref(), Some(&media));
    assert!(kept.blobs.is_empty());
}
