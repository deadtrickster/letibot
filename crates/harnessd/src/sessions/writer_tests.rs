//! Two daemons, one store, one session - the guard [`crate::writer`] exists for, driven with
//! real `Sessions` and a real store file. It lives here because a test that appends a row needs the
//! harness `Sessions` holds, which is this module's field.

use std::path::PathBuf;

use letibot_sessionlog::registry::{Registry, SessionSource};
use letibot_tokencore::store::Store;

use crate::config::Config;
use crate::harness::Parts;
use crate::sessions::{Sessions, StoreSessions};

/// A directory that removes itself.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        // A runtime dir of the test binary's own: these tests read `lifecycle::rundir()`, which
        // resolves the box's live one - where a running seat keeps its job logs - when nothing sets
        // XDG_RUNTIME_DIR, and refuses it outright under test.
        letibot_testenv::isolate();
        let path =
            std::env::temp_dir().join(format!("letibot-writer-{tag}-{}-{}", std::process::id(), {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }));
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A config for one daemon seated on `dir`, with the store the two of them share.
fn a_daemon_on(dir: &std::path::Path, db: &std::path::Path) -> Config {
    let mut cfg = Config::for_this_box(dir);
    cfg.vocab_gguf = crate::vocab_gguf();
    // A temp store, never the daemon's own.
    cfg.store = Some(db.to_path_buf());
    cfg.session_id = "s-contended".into();
    cfg.http_retries = 0;
    cfg
}

/// A registry holding the session, which `Sessions::open_first` requires: a daemon's first session
/// is registered by its startup, and one registry per daemon is what makes two of them two.
fn a_daemon(cfg: &Config) -> std::sync::Arc<Registry> {
    let registry = Registry::new();
    registry
        .create(&cfg.session_id, "", Sessions::wiring(cfg))
        .expect("the daemon's own session registers");
    registry
}

/// A second `Sessions` on one store file is REFUSED, by name, before a row is written.
/// Otherwise the store refuses the second's rows and the transcript keeps a hole no restart can
/// repair.
#[test]
fn a_second_session_cannot_write_one_transcript() {
    let Some(_) = crate::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("refused");
    let db = dir.0.join("sessions.db");
    let cfg = a_daemon_on(&dir.0, &db);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");

    // A registry of its own, as every daemon has.
    let mut first = Sessions::open_first(&parts, cfg.clone(), a_daemon(&cfg))
        .expect("the first daemon opens its session");

    // A second daemon's open of the SAME id on the same file: two `Sessions`, two registries, one
    // `sessions.db` - the shape of two daemons without the second process.
    let refusal = Sessions::open_first(&parts, cfg.clone(), a_daemon(&cfg))
        .err()
        .expect("two processes may not write one transcript")
        .to_string();
    assert!(
        refusal.contains("is being written by another process"),
        "the refusal names the reason, not just a failure: {refusal}"
    );
    assert!(
        refusal.contains("s-contended"),
        "and the session it is about: {refusal}"
    );
    assert!(
        refusal.contains(&std::process::id().to_string()),
        "and the process holding it, by pid, so a person can find it: {refusal}"
    );

    // The refused open wrote nothing: the row is still the first daemon's, and there is one.
    let store = Store::open(&db).expect("the store reopens");
    let holder = store
        .session_writer("s-contended")
        .expect("the writer row reads")
        .expect("the first daemon still holds it");
    assert_ne!(holder.owner, "", "the claim names its owner: {holder:?}");

    // The transcript reads back as a chain - what interleaving would break, silently.
    first
        .open
        .get_mut("s-contended")
        .expect("the first daemon holds the harness")
        .note_to_model("a row written while another daemon was refused")
        .expect("the append goes through");
    let loaded = store
        .load_transcript("s-contended#t0")
        .expect("the transcript is a chain, not a hole");
    assert_eq!(loaded.items.len(), 1, "one row, written by one writer");

    // The claim goes back with the harness, so a restart is not refused by its predecessor.
    drop(first);
    assert!(
        store
            .session_writer("s-contended")
            .expect("the writer row reads")
            .is_none(),
        "the claim is dropped with the harness"
    );
    Sessions::open_first(&parts, cfg.clone(), a_daemon(&cfg))
        .expect("a restart opens the session it left");
}

/// The resume door's question, answered from the writer row: a session a live process holds is
/// named as held - here by the first `Sessions`, standing where another daemon would - and the
/// claim gone, nobody holds it. The door reads this before it announces a restore; the open
/// refuses the same session by the same rule (`writer::held`), so the two cannot disagree.
#[test]
fn the_resume_door_is_told_who_holds_a_session_by_the_rule_the_open_refuses_by() {
    let dir = TempDir::new("holder");
    let db = dir.0.join("sessions.db");
    let cfg = a_daemon_on(&dir.0, &db);
    let source = StoreSessions::open(&cfg).expect("the source opens the store");
    assert!(
        source.holder_of("s-contended").is_none(),
        "nobody holds a session nobody opened"
    );

    // A claim taken the way a daemon takes one, without the vocabulary the harness needs: the
    // row is the whole of the fact the door reads.
    let store = Store::open(&db).expect("the store opens");
    store
        .claim_session_writer(
            "s-contended",
            "elsewhere/1/1",
            std::process::id(),
            &crate::mergequeue::lease::this_daemon().host,
            // Made now: a claim this pid made before a re-exec started this image is takeable.
            letibot_sessionlog::registry::now_ms(),
            0,
        )
        .expect("the claim writes");
    let holder = source
        .holder_of("s-contended")
        .expect("a live process holds it");
    assert_eq!(holder.pid, std::process::id(), "the holder by pid");
    assert_eq!(holder.host, crate::mergequeue::lease::this_daemon().host);

    // The claim given back: the same question answers nobody, and a resume is the ordinary one.
    store
        .release_session_writer("s-contended", "elsewhere/1/1")
        .expect("the claim is released");
    assert!(source.holder_of("s-contended").is_none(), "released");
}

/// The sentence a head is owed when the daemon it reached found the session held ELSEWHERE: the
/// process, the folder the runtime record places it in, and the one command that opens the session
/// there. Without the folder the head can only say "shutting down", which is the defect.
#[test]
fn a_session_held_by_another_launched_daemon_says_where_to_open_it() {
    let dir = TempDir::new("elsewhere");
    let db = dir.0.join("sessions.db");
    let store = Store::open(&db).expect("the store opens");

    // A live process that is NOT this one: the guard reads a daemon's claim, and a test process's
    // own claim is not a refusal (`held_elsewhere` says so).
    let mut holder = std::process::Command::new("/bin/sleep")
        .arg("60")
        .spawn()
        .expect("a stand-in for the other daemon");
    let pid = holder.id();
    store
        .claim_session_writer(
            "s-contended",
            &format!("elsewhere/{pid}/1"),
            pid,
            &crate::mergequeue::lease::this_daemon().host,
            letibot_sessionlog::registry::now_ms(),
            0,
        )
        .expect("the claim writes");

    // The record a launcher writes beside its socket. It lands in THIS box's runtime dir - there
    // is one per box and the reader has no other door - under a name of its own, and it is removed
    // below.
    let rundir = letibot_tools::lifecycle::rundir();
    std::fs::create_dir_all(&rundir).expect("the runtime dir");
    let record = rundir.join(format!("held-test-{}-{pid}.json", std::process::id()));
    let elsewhere = dir.0.join("llama.cpp-cachetier");
    std::fs::write(
        &record,
        serde_json::json!({
            "workspace": elsewhere.display().to_string(),
            "socket": dir.0.join("far.sock").display().to_string(),
            "pid": pid,
            "role": "leticode",
        })
        .to_string(),
    )
    .expect("the daemon record");

    let said = crate::writer::held_elsewhere(&store, "s-contended").expect("it is held elsewhere");
    assert!(
        said.contains(&format!("held by the daemon of {}", elsewhere.display())),
        "the holder's folder comes from the runtime record: {said}"
    );
    assert!(
        said.contains(&format!("pid {pid}")),
        "and the process, so a person can find it: {said}"
    );
    assert!(
        said.contains(&format!(
            "cd {} && letibot --session s-contended",
            elsewhere.display()
        )),
        "and the way in, spelled out: {said}"
    );

    // Our own claim is not somebody else's: a daemon that took the row and failed at something
    // else must not be sent to the folder it is already in.
    store
        .release_session_writer("s-contended", &format!("elsewhere/{pid}/1"))
        .expect("the claim is released");
    store
        .claim_session_writer(
            "s-contended",
            &format!("mine/{}/1", std::process::id()),
            std::process::id(),
            &crate::mergequeue::lease::this_daemon().host,
            letibot_sessionlog::registry::now_ms(),
            0,
        )
        .expect("this process's claim writes");
    assert!(
        crate::writer::held_elsewhere(&store, "s-contended").is_none(),
        "this process's own claim is not a refusal"
    );
    let _ = holder.kill();
    let _ = holder.wait();
    let _ = std::fs::remove_file(&record);
}
