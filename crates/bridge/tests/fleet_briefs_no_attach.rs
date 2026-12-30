//! The fleet listing reads a daemon's session briefs without seating a head: no `HeadAttached`
//! on the session's log, no head in its hub, and the same rows the attach's `Hello` produced. A
//! daemon from before the frame is asked the old way, once per moment rather than once per page.

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use letibot_bridge::daemon;
use letibot_bridge::fleet;
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::{Caps, ClientFrame, ServerFrame};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::{ServerHandle, serve_registry};
use letibot_sessionlog::wire::{FrameReader, FrameWriter};
use letibot_tokencore::store::{SessionRecord, Store};

const SESSION: &str = "s-listed";
const TIMEOUT: Duration = Duration::from_secs(5);

/// A directory that removes itself, named for the test and this run so a leftover from a killed
/// run is never this run's socket.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-fleet-briefs-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The store row the listing reads: a top-level session in `workspace`.
fn put(db: &Path, id: &str, workspace: &str) {
    let store = Store::open(db).expect("the store opens");
    store
        .put_session(&SessionRecord {
            id: id.into(),
            title: Some("listed one".into()),
            model_id: "test-model".into(),
            dialect_sha: "d".into(),
            workspace_root: workspace.into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .expect("the session is stored");
    store
        .set_remote_control(id, true)
        .expect("remote-control is stored");
}

/// A daemon holding `SESSION` live, at the socket the listing hashes `workspace` to.
fn daemon_on(run: &Path, workspace: &str) -> (Arc<Registry>, PathBuf, ServerHandle) {
    let registry = Registry::new();
    registry
        .create(SESSION, "listed one", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let socket = run.join(format!("{}.sock", daemon::key(Path::new(workspace))));
    let handle = serve_registry(registry.clone(), &socket).expect("the socket binds");
    (registry, socket, handle)
}

/// A listing read the seatless way is a read and nothing else: the row is there, live, and the
/// session never had a head. The metric the attach used to record is a tap on `HeadAttached`, so
/// no event on the hub's log is the same fact the metric would have shown.
#[test]
fn the_listing_reads_a_daemon_without_seating_a_head() {
    letibot_testenv::isolate_data();
    let dir = TempDir::new("seatless");
    let run = dir.0.join("run");
    std::fs::create_dir_all(&run).expect("the run dir");
    let workspace = dir.0.join("ws").to_str().unwrap().to_string();
    let db = dir.0.join("sessions.db");
    put(&db, SESSION, &workspace);
    let (registry, socket, _handle) = daemon_on(&run, &workspace);

    let rows = fleet::head_rows(&db, &run, "box", false, TIMEOUT).expect("the listing reads");
    let row = rows
        .iter()
        .find(|r| r.id == SESSION)
        .expect("the session is listed");
    assert!(row.live, "the daemon answered for it: {row:?}");
    assert_eq!(row.state, "idle", "the daemon holds it, idle: {row:?}");

    let hub = registry.get(SESSION).expect("the session's hub");
    assert_eq!(hub.attached_heads(), 0, "a listing seated no head");
    let events = hub.retained();
    let attached: Vec<&SessionEvent> = events
        .iter()
        .map(|e| &e.event)
        .filter(|e| matches!(e, SessionEvent::HeadAttached { .. }))
        .collect();
    assert!(
        attached.is_empty(),
        "a listing recorded no attach: {attached:?}"
    );

    // The same briefs as before, by construction: the seatless answer is the list the `Hello` of
    // an attach carries. Attaching now says so, and seats the head the listing did not.
    let (mut client, hello, _reader) = HeadClient::attach(
        &socket,
        SESSION,
        0,
        "remote",
        "letibot-fleet",
        Caps::default(),
    )
    .expect("the attach is answered");
    let ServerFrame::Hello { sessions, .. } = hello else {
        panic!("the attach is answered with a Hello");
    };
    let from_attach: Vec<(String, bool, &'static str)> = sessions
        .iter()
        .filter(|b| b.live)
        .map(|b| (b.session_id.clone(), true, fleet::state_of(b)))
        .collect();
    let from_listing: Vec<(String, bool, &'static str)> = rows
        .iter()
        .filter(|r| r.live)
        .map(|r| (r.id.clone(), r.live, r.state))
        .collect();
    assert_eq!(from_listing, from_attach, "the listing is the Hello's list");
    let _ = client.detach();
    // The head leaves when the daemon's reader takes the detach, which is not the moment we send it.
    letibot_sessionlog::testing::wait_until("the proof attach to leave", || {
        hub.attached_heads() == 0
    });
}

/// A daemon from before the frame: it cannot parse `session_briefs`, so it closes the socket
/// without a word, and the listing falls back to the attach it always made. The marker that this
/// socket is old means a burst of page loads probes it once, not once apiece.
#[test]
fn an_old_daemon_is_asked_the_old_way_and_probed_once() {
    letibot_testenv::isolate_data();
    let dir = TempDir::new("old");
    let run = dir.0.join("run");
    std::fs::create_dir_all(&run).expect("the run dir");
    let workspace = dir.0.join("ws").to_str().unwrap().to_string();
    let db = dir.0.join("sessions.db");
    put(&db, SESSION, &workspace);
    let socket = run.join(format!("{}.sock", daemon::key(Path::new(&workspace))));

    let registry = Registry::new();
    registry
        .create(SESSION, "listed one", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let briefs = Arc::new(AtomicUsize::new(0));
    let attaches = Arc::new(AtomicUsize::new(0));
    let listener = UnixListener::bind(&socket).expect("an old daemon binds its socket");
    let (reg, briefs_seen, attach_seen) = (registry.clone(), briefs.clone(), attaches.clone());
    let server = std::thread::spawn(move || {
        // Bounded so the thread ends with the test rather than outliving it.
        for conn in listener.incoming().take(8) {
            let Ok(stream) = conn else { continue };
            let (reg, briefs_seen, attach_seen) =
                (reg.clone(), briefs_seen.clone(), attach_seen.clone());
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let mut reader = FrameReader::new(stream.try_clone().expect("a clone"));
                let first: serde_json::Value = match reader.read() {
                    Ok(frame) => frame,
                    Err(_) => return,
                };
                if first.get("frame").and_then(|f| f.as_str()) == Some("session_briefs") {
                    briefs_seen.fetch_add(1, Ordering::SeqCst);
                    // What a build before the frame does with it: nothing to say, and the socket
                    // goes. The listing reads that as "ask again the way you used to".
                    drop(stream);
                    return;
                }
                let Ok(session) = first
                    .get("session_id")
                    .and_then(|s| s.as_str())
                    .map(str::to_string)
                    .ok_or("not an attach")
                else {
                    return;
                };
                attach_seen.fetch_add(1, Ordering::SeqCst);
                let mut writer = FrameWriter::new(stream.try_clone().expect("a writer"));
                let _ = writer.write(&ServerFrame::Hello {
                    protocol_version: 99,
                    session_id: session.clone(),
                    head_id: "h-old".into(),
                    dropped: 0,
                    snapshot: None,
                    resumed_from: None,
                    scrubbed: Default::default(),
                    wiring: SessionWiring::default(),
                    sessions: reg.list(),
                });
                // The reader detaches and hangs up; the daemon has had its say either way.
                let _ = reader.read::<ClientFrame>();
            });
        }
    });
    std::mem::forget(server);

    // The first listing probes the frame, is hung up on, and attaches instead.
    let rows =
        fleet::head_rows_cached(&db, &run, "box", false, TIMEOUT).expect("the listing reads");
    let row = rows
        .iter()
        .find(|r| r.id == SESSION)
        .expect("the session is listed");
    assert!(row.live, "the attach carried the list: {row:?}");
    assert_eq!(briefs.load(Ordering::SeqCst), 1, "the frame was tried");
    assert_eq!(
        attaches.load(Ordering::SeqCst),
        1,
        "and the attach answered"
    );

    // A burst of page loads is one read of this daemon, old or new.
    let _ = fleet::head_rows_cached(&db, &run, "box", false, TIMEOUT).expect("a cached listing");
    assert_eq!(
        attaches.load(Ordering::SeqCst),
        1,
        "the moment cache asked neither time"
    );

    // A read that acts on the answer goes to the daemon again - and does not re-probe a socket
    // already known to be old.
    let _ = fleet::head_rows(&db, &run, "box", false, TIMEOUT).expect("a fresh listing");
    assert_eq!(
        attaches.load(Ordering::SeqCst),
        2,
        "the fresh read attached"
    );
    assert_eq!(
        briefs.load(Ordering::SeqCst),
        1,
        "the old socket is not probed again within the marker's window"
    );
}
