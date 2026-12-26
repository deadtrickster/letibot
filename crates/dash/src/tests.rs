use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use super::*;

struct Box_ {
    root: PathBuf,
    env: Env,
    told: Arc<Mutex<Vec<String>>>,
}

fn scratch(tag: &str) -> Box_ {
    let root = std::env::temp_dir().join(format!("dash-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let told = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    let env = Env {
        dir: root.join("dashboards"),
        store: root.join("store"),
        artifactd: None,
        path: None,
        components_js: root.join("none.js"),
        attention: Some(Arc::new(move |_who: Option<&str>, words: &str| {
            sink.lock().unwrap().push(words.to_string());
        })),
    };
    Box_ { root, env, told }
}

fn spec(b: &Box_, pid: u32, start: u64) -> Value {
    json!({
        "id": "copy", "title": "Copy", "owner": "job",
        "sources": {
            "job": {"kind": "proc", "pid": pid, "start": start},
            "log": {"kind": "file", "path": b.root.join("job.log"), "parse": "rsync-progress2", "expect_s": 15}
        },
        "min_publish_s": 0,
        "doc": {"type": "dashboard", "id": "dash", "title": "Copy", "tiles": [
            {"type": "progress", "id": "copy", "label": "Copied", "max": 100,
             "bind": {"value": "log.percent", "rate": "log.rate"}},
            {"type": "series", "id": "trend", "label": "Bytes", "bind": {"points": "log.bytes"}},
            {"type": "log", "id": "tail", "bind": {"lines": "log.lines"}}]}
    })
}

fn age(path: &Path, secs: u64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn a_live_page_goes_stale_once_then_freezes_when_its_owner_ends_and_is_collected() {
    let b = scratch("life");
    let me = std::process::id();
    let start = sources::proc_start(me).unwrap();
    let log = b.root.join("job.log");
    std::fs::write(&log, "  1,000  10%  1.00MB/s  0:01:00\r").unwrap();
    store(&b.env.dir, &spec(&b, me, start)).unwrap();

    let now = now_ms();
    assert_eq!(pass(&b.env, "copy", now).unwrap(), Outcome::Live);
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(b.env.dir.join("copy/out/doc.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(letibot_wire::ui::validate(&doc), vec![]);
    assert_eq!(doc["tiles"][0]["value"], 10);
    assert_eq!(doc["tiles"][0]["source"], "log");
    assert_eq!(doc["tiles"][0]["expect_s"], 15.0);
    assert_eq!(doc["live"]["state"], "live");
    assert!(b.told.lock().unwrap().is_empty());

    // The log goes silent past twice its interval: attention once, not once per pass.
    std::fs::write(&log, "  2,000  20%  1.00MB/s  0:00:50\r").unwrap();
    age(&log, 60);
    pass(&b.env, "copy", now_ms()).unwrap();
    pass(&b.env, "copy", now_ms()).unwrap();
    let told = b.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("log silent for 60 s, expected every 15 s"),
        "{told:?}"
    );

    // The owner ends: one last reading, the page is final with the reason, and stays so.
    let mut s = spec(&b, me, start + 1);
    s["exit_file"] = json!(b.root.join("exit"));
    std::fs::write(b.root.join("exit"), "0\n").unwrap();
    std::fs::write(b.env.dir.join("copy/spec.json"), s.to_string()).unwrap();
    assert_eq!(pass(&b.env, "copy", now_ms()).unwrap(), Outcome::Final);
    let st = load_state(&b.env.dir, "copy");
    assert_eq!(st.reason, "the job ended with exit 0");
    assert!(st.final_published);
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(b.env.dir.join("copy/out/doc.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(doc["live"]["state"], "final");
    assert_eq!(doc["tiles"][0]["value"], 20);
    let versions = st.versions;
    assert_eq!(pass(&b.env, "copy", now_ms()).unwrap(), Outcome::Final);
    assert_eq!(
        load_state(&b.env.dir, "copy").versions,
        versions,
        "a frozen page is not republished"
    );

    // Past its TTL the page and its spec go.
    let later = st.frozen_at + DEFAULT_TTL_S * 1000 + 1;
    assert_eq!(pass(&b.env, "copy", later).unwrap(), Outcome::Collected);
    assert!(list(&b.env.dir).is_empty());
    let _ = std::fs::remove_dir_all(&b.root);
}

#[test]
fn state_survives_a_restart_and_history_continues() {
    let b = scratch("resume");
    let me = std::process::id();
    let log = b.root.join("job.log");
    std::fs::write(&log, "  1,000  10%  1.00MB/s  0:01:00\r").unwrap();
    store(&b.env.dir, &spec(&b, me, sources::proc_start(me).unwrap())).unwrap();
    pass(&b.env, "copy", now_ms()).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&log, "  3,000  30%  1.00MB/s  0:00:40\r").unwrap();
    // A new process would read only the files: nothing else carries over.
    pass(&b.env, "copy", now_ms()).unwrap();
    let st = load_state(&b.env.dir, "copy");
    let pts: Vec<f64> = st.history["log.bytes"].iter().map(|p| p.1).collect();
    assert_eq!(pts, vec![1000.0, 3000.0]);
    let _ = std::fs::remove_dir_all(&b.root);
}

#[test]
fn a_page_with_no_owner_and_silent_sources_is_orphaned_once() {
    let b = scratch("orphan");
    let log = b.root.join("job.log");
    std::fs::write(&log, "x\n").unwrap();
    age(&log, 1000);
    let mut s = spec(&b, 1, 0);
    s.as_object_mut().unwrap().remove("owner");
    s["sources"].as_object_mut().unwrap().remove("job");
    store(&b.env.dir, &s).unwrap();
    assert_eq!(pass(&b.env, "copy", now_ms()).unwrap(), Outcome::Orphan);
    assert_eq!(pass(&b.env, "copy", now_ms()).unwrap(), Outcome::Orphan);
    let told = b.told.lock().unwrap().clone();
    assert_eq!(
        told.iter().filter(|t| t.contains("orphaned")).count(),
        1,
        "{told:?}"
    );
    let _ = std::fs::remove_dir_all(&b.root);
}

#[test]
fn an_invalid_spec_is_refused_before_it_is_stored() {
    let b = scratch("invalid");
    let mut s = spec(&b, 1, 0);
    s["doc"]["tiles"][0]["bind"]["value"] = json!("nowhere.percent");
    let err = store(&b.env.dir, &s).unwrap_err();
    assert!(err.contains("no source nowhere"), "{err}");
    s = spec(&b, 1, 0);
    s["sources"]["log"]["parse"] = json!({"regex": "(?<x"});
    assert!(store(&b.env.dir, &s).unwrap_err().contains("regex"));
    assert!(list(&b.env.dir).is_empty());
    let _ = std::fs::remove_dir_all(&b.root);
}

#[test]
fn one_supervisor_holds_a_directory() {
    let b = scratch("lock");
    let first = try_lock(&b.env.dir).unwrap();
    assert!(first.is_some());
    assert!(try_lock(&b.env.dir).unwrap().is_none());
    drop(first);
    assert!(try_lock(&b.env.dir).unwrap().is_some());
    let _ = std::fs::remove_dir_all(&b.root);
}

#[test]
fn iso_is_rfc3339_utc() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(1_766_568_600_123), "2025-12-24T09:30:00.123Z");
    assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
}

#[test]
fn a_state_of_another_shape_keeps_its_lifecycle() {
    let b = scratch("shape");
    std::fs::create_dir_all(b.env.dir.join("old")).unwrap();
    std::fs::write(
        b.env.dir.join("old/state.json"),
        r#"{"status":"final","reason":"the job ended","history":{"log.bytes":[["2026-12-24T09:00:00Z",1]]},"readings":{"log":{"at":"x"}},"frozen_at":5}"#,
    )
    .unwrap();
    let st = load_state(&b.env.dir, "old");
    assert_eq!((st.status.as_str(), st.frozen_at), ("final", 5));
    let _ = std::fs::remove_dir_all(&b.root);
}
