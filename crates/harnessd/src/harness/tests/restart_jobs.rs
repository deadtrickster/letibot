//! What a restart notice says about a session's jobs: only the ones live at the interruption, an
//! output file the session still holds named rather than called gone, and never an ending the
//! model has already read.

use super::*;
use letibot_tokencore::store::{JobContext, JobRecord, SessionRecord, Store};
use letibot_transcript::{ToolCall, TranscriptItem};

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }

    fn store(&self) -> std::path::PathBuf {
        self.0.join("sessions.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The daemon that wrote everything a restart finds.
const EARLIER: &str = "d-the-earlier-one";
const SID: &str = "s-restart-jobs";

/// The store an earlier daemon left: its own life, stopped two minutes ago, and the session row.
fn the_earlier_daemon(dir: &Scratch) {
    let store = Store::open(&dir.store()).expect("a store");
    let now = letibot_sessionlog::event::now_ms();
    store
        .life_started(EARLIER, now - 3_600_000)
        .expect("the earlier daemon began");
    store
        .life_stopped(EARLIER, now - 120_000)
        .expect("the earlier daemon stopped");
    store
        .put_session(&SessionRecord {
            id: SID.into(),
            title: None,
            model_id: "a model".into(),
            dialect_sha: "a dialect".into(),
            workspace_root: dir.0.display().to_string(),
            owner: "dead".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("the earlier daemon's row");
}

/// A session over `dir`'s store on the byte vocabulary - no GGUF, so the fixtures here run on any
/// box.
fn opened(dir: &Scratch) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.store());
    cfg.session_id = SID.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    Harness::open(&parts, cfg, Hub::new(SID)).expect("the session opens")
}

/// Rows written into the store behind the open harness's back: what a daemon that died mid-turn
/// left. The first open wrote this session's transcript, so the chain and the anchor are its own.
fn stage_rows(dir: &Scratch, items: &[TranscriptItem]) {
    let store = Store::open(&dir.store()).expect("the store");
    let transcript = store
        .current_transcript_id(SID)
        .expect("the store is readable")
        .expect("the open wrote this session's transcript");
    let prefix_id = store
        .transcript_prefix_id(&transcript)
        .expect("readable")
        .expect("a transcript has a prefix");
    let (prefix_tokens, h_init) = store
        .get_stable_prefix(&prefix_id)
        .expect("the prefix is readable");
    let tokens: Vec<u32> = vec![7, 8, 9];
    let mut h = h_init;
    for (seq, item) in items.iter().enumerate() {
        h = letibot_tokencore::ledger::chain(&h, &tokens);
        let row = letibot_tokencore::ledger::LedgerRow {
            item_id: format!("{transcript}.{seq}"),
            tok_offset: (prefix_tokens.len() + seq * tokens.len()) as u32,
            tok_len: tokens.len() as u32,
            h_k: h,
        };
        store
            .append_item(&transcript, seq as u32, item, &row, &tokens)
            .expect("the row is appended");
    }
}

/// Date every row of the session `ago_ms` before now, so "what was running when this turn began"
/// has a clock: rows are append-only in SQL, and the trigger is lifted as `age_session` does.
fn age_rows(dir: &Scratch, ago_ms: u64) {
    let store = Store::open(&dir.store()).expect("the store");
    let at = (letibot_sessionlog::event::now_ms().saturating_sub(ago_ms)) as i64;
    let conn = store.connection_of("transcript_item");
    conn.execute("DROP TRIGGER IF EXISTS transcript_item_no_update", ())
        .expect("the trigger is lifted");
    conn.execute(
        "UPDATE transcript_item SET created_at = ?2 WHERE transcript_id IN \
         (SELECT id FROM transcript WHERE session_id = ?1)",
        (SID, at),
    )
    .expect("its rows are dated");
}

fn job(handle: &str, command: &str, state: &str, elapsed_ms: u64) -> JobRecord {
    JobRecord {
        handle: handle.into(),
        command: command.into(),
        how: String::new(),
        state: state.into(),
        produced: 512,
        elapsed_ms,
        redirect: None,
    }
}

fn context(handle: &str, started_ms: u64) -> JobContext {
    JobContext {
        handle: handle.into(),
        slug: None,
        cwd: "/somewhere".into(),
        instance: EARLIER.into(),
        started_ms,
    }
}

/// One row saying the model asked for something: the row an interrupted turn begins with.
fn asked(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// The call the model issued when the daemon stopped: a turn with a call and no answer after it.
fn mid_call() -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_restart".into(),
            name: "bash".into(),
            arguments: r#"{"command":"cargo test"}"#.into(),
        }],
        truncated: false,
    }
}

/// A job that ended before the turn a restart cut off began is not what the session was running:
/// the notice lists only the jobs live at the interruption, and the ending it drops is recorded as
/// told so no later restart says it either.
#[test]
fn a_job_that_ended_before_the_interrupted_turn_is_not_listed() {
    let dir = Scratch::new("restart-jobs-before");
    the_earlier_daemon(&dir);
    // A first open so the session has the transcript the fixture writes into.
    drop(opened(&dir));
    stage_rows(&dir, &[asked("carry on"), mid_call()]);
    let now = letibot_sessionlog::event::now_ms();
    {
        let store = Store::open(&dir.store()).expect("the store");
        // Ended at 3h58m ago: four hours before now, after ninety seconds of running.
        store
            .put_job(SID, &job("j-old", "make", "running", 0))
            .expect("the row");
        store
            .put_job_context(SID, &context("j-old", now - 4 * 3_600_000))
            .expect("its context");
        store
            .put_job(SID, &job("j-old", "make", "exited 1", 90_000))
            .expect("its end");
        // Ended at 2h54m ago: inside the turn the restart cut off, so it is what was running.
        store
            .put_job(SID, &job("j-live", "make check", "running", 0))
            .expect("the row");
        store
            .put_job_context(SID, &context("j-live", now - 2 * 3_600_000 - 55 * 60_000))
            .expect("its context");
        store
            .put_job(SID, &job("j-live", "make check", "exited 0", 60_000))
            .expect("its end");
    }
    // The turn began three hours ago.
    age_rows(&dir, 3 * 3_600_000);
    let mut h = opened(&dir);
    let notice = h
        .restore_after_restart()
        .expect("the restart is said over what ended");
    eprintln!("--- what the model is told ---\n{notice}");
    assert!(
        !notice.contains("j-old"),
        "a job that ended before the interrupted turn began was listed: {notice}"
    );
    assert!(
        notice.contains("j-live"),
        "the job that ended inside the interrupted turn was dropped: {notice}"
    );
    // And the dropped ending is not re-listed by the next restart: said to nobody, it is kept out
    // of every reader's list rather than warned about at each open.
    let store = Store::open(&dir.store()).expect("the store");
    assert!(
        !store
            .undelivered_jobs(SID)
            .expect("readable")
            .iter()
            .any(|j| j.handle == "j-old"),
        "the ending the notice dropped is still owed"
    );
}

/// A job the model has read the output of is not an ending nobody was told about: the read is
/// recorded as the delivery, so a restart does not list it.
#[test]
fn a_job_the_model_read_is_not_an_undelivered_ending() {
    let dir = Scratch::new("restart-jobs-read");
    the_earlier_daemon(&dir);
    let now = letibot_sessionlog::event::now_ms();
    {
        let store = Store::open(&dir.store()).expect("the store");
        store
            .put_job(SID, &job("j9", "make", "running", 0))
            .expect("the row");
        store
            .put_job_context(SID, &context("j9", now - 60_000))
            .expect("its context");
        store
            .put_job(SID, &job("j9", "make", "exited 0", 30_000))
            .expect("its end");
    }
    let mut h = opened(&dir);
    let watched = h.job_watch.clone().expect("the session watches jobs");
    watched.read_job("j9");
    let store = Store::open(&dir.store()).expect("the store");
    assert!(
        !store
            .undelivered_jobs(SID)
            .expect("readable")
            .iter()
            .any(|j| j.handle == "j9"),
        "a job the model read is still an undelivered ending"
    );
    let notice = h.restore_after_restart().unwrap_or_default();
    assert!(
        !notice.contains("j9"),
        "a job the model read was listed as never delivered: {notice}"
    );
}
