//! A delivery that arrives while a fold runs is HELD by the daemon and said after the summary.
//!
//! A room message, a task result and a job's end are the newest rows a conversation has, and a
//! fold replaces the conversation they arrived in. Said into the history before the fork they are
//! folded away with it; left in the pens they wait for a wake that may be another fold away. So the
//! fold is the door: it takes once, after the summary, and marks what it said. A fold that fails
//! takes nothing, so the same delivery is still owed and the next door says it in the conversation
//! as it was.

use super::*;

use crate::delivery::LOG;
use letibot_room::chat::Reach;
use std::sync::{Arc, Mutex};

/// A scratch directory that removes itself.
struct Scratch(PathBuf);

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
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    /// The delivery log's lines, parsed.
    fn records(&self, sid: &str) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.0.join("logs").join(sid).join(LOG))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("a record line is JSON"))
            .collect()
    }
}

/// What a test does on every provider call, told whether the call is the fold's summary turn - so
/// a fixture can have something arrive during a turn AND something during the fold.
type During = Box<dyn FnMut(bool) + Send>;

/// The slot a fixture fills with what happens while the fold runs: it is set AFTER the harness is
/// open, because the thing a test does usually needs the harness (its watcher set, its store).
type DuringSlot = Arc<Mutex<Option<During>>>;

/// A provider that answers every round with `done`, and on every call hands its `during` the
/// whether-this-is-the-summary flag, so a fixture can have something arrive during a turn and
/// something else while the fold's summary is in flight. `fails` makes the summary call fail, which
/// is a fold that does not land.
struct Folding {
    during: DuringSlot,
    fails: bool,
}

impl letibot_backend::MessagesBackend for Folding {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "glm"
    }
    fn model(&self) -> &str {
        "glm-5.3"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let summary = req
            .items
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("## Objective"));
        if let Some(f) = self
            .during
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            f(summary);
        }
        if !summary {
            return Ok(letibot_backend::Completion {
                text: "done".into(),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                finish: letibot_backend::Finish::Stop,
                cost: letibot_backend::TurnCost {
                    meter: letibot_backend::Meter::Metered,
                    prompt_tokens: 10,
                    cached_tokens: 0,
                    generated_tokens: 1,
                    wall_ms: 1,
                    micros_usd: None,
                },
                raw_usage: None,
                thoughts: Vec::new(),
            });
        }
        if self.fails {
            return Err(letibot_backend::BackendError::unreachable(
                "the summary turn never answered",
                None,
            ));
        }
        Ok(letibot_backend::Completion {
            text: "## Objective\n- a record of the work so far\n".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 1,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A session on `dir`'s store whose provider runs its `during` while a fold's summary is in flight,
/// and the slot the test fills once it has the harness in hand.
fn folding(dir: &Scratch, id: &str, fails: bool) -> (Harness, DuringSlot) {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    // The delivery record is written under the session's logs directory, which a fixture keeps in
    // its own scratch tree rather than in the box's.
    cfg.logs_root = Some(dir.0.join("logs"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let during: DuringSlot = Arc::default();
    h.provider = Some(Box::new(Folding {
        during: during.clone(),
        fails,
    }));
    (h, during)
}

/// The rows the store holds for one transcript, in `seq` order, as `(kind, body)`.
fn stored_rows(h: &Harness) -> Vec<(String, String)> {
    let store = h.store.as_ref().expect("a store");
    store
        .recall_rows(&h.session.transcript_id, usize::MAX)
        .expect("the transcript's rows")
        .into_iter()
        .map(|(_, kind, json, _)| {
            let item: TranscriptItem = serde_json::from_str(&json).expect("a row");
            (kind, letibot_sessionlog::view::body_of(&item))
        })
        .collect()
}

/// A room message pushed the way the link pushes one.
fn a_dm(me: &str, seq: u64, body: &str) {
    crate::room::wake::push_chat_in(
        me,
        "project/0123456789ab",
        seq,
        Reach::Dm,
        format!("#{seq} from s-peer to @you\n> {body}"),
        false,
        false,
    );
}

/// Where `needle` sits in the stored rows, and how many rows carry it.
fn where_it_is(rows: &[(String, String)], needle: &str) -> (Option<usize>, usize) {
    let at = rows.iter().position(|(_, b)| b.contains(needle));
    let times = rows.iter().filter(|(_, b)| b.contains(needle)).count();
    (at, times)
}

/// The pen is one per process: a test that reads it starts from empty.
fn clear_the_pen(sid: &str) {
    let _ = crate::room::wake::hold(sid);
}

/// A room message that arrives while the fold's summary turn is in flight is said ONCE, into the
/// base the fold lands, after the summary - never into the history the summary stands in for.
#[test]
fn a_dm_that_arrives_during_a_fold_lands_after_the_summary() {
    let dir = Scratch::new("fold-dm");
    let sid = "s-fold-dm";
    clear_the_pen(sid);
    let (mut h, during) = folding(&dir, sid, false);
    *during.lock().unwrap() = Some(Box::new(move |summary| {
        if summary {
            a_dm(sid, 2546, "is the branch landed?");
            a_dm(sid, 2548, "and the second one");
        }
    }));
    h.submit_operator("first").expect("the first turn runs");
    let fold = h.compact().expect("the fold lands");

    let rows = stored_rows(&h);
    let (at, times) = where_it_is(&rows, "#2546 from s-peer");
    assert_eq!(times, 1, "said once: {rows:#?}");
    let at = at.expect("the message arrived during the fold and was never said after it");
    assert_eq!(
        rows[0].0, "system",
        "the fold's record is the first row: {rows:#?}"
    );
    assert!(
        at > 0,
        "the message is in the history the summary replaced: {rows:#?}"
    );
    assert_eq!(
        where_it_is(&rows, "#2548 from s-peer").1,
        1,
        "the second message, once: {rows:#?}"
    );
    let text = &rows[at].1;
    assert!(
        text.find("#2546").unwrap_or(usize::MAX) < text.find("#2548").unwrap_or(0),
        "in the order they arrived: {text}"
    );
    // And it is the base's own row, at its end: nothing of the old conversation follows it.
    assert_eq!(at, rows.len() - 1, "{rows:#?}");
    // The pen is empty because the fold took it, not because nothing was queued.
    assert_eq!(
        crate::room::wake::waiting(sid),
        0,
        "the fold held it and said it; the pen is not still holding it"
    );
    // And it is in the conversation the fold landed, not the one it replaced.
    assert_ne!(fold.fork.transcript_id, fold.fork.parent_id);
    assert_eq!(h.transcript_id, fold.fork.transcript_id);

    // And no later wake says it again.
    let _ = h.wake().expect("the wake runs");
    assert_eq!(
        stored_rows(&h)
            .iter()
            .filter(|(_, b)| b.contains("#2546 from s-peer"))
            .count(),
        1,
        "said twice"
    );
}

/// The same for a job's end: the `[meanwhile]` line is in the base the fold landed, once, after the
/// summary - and the delivery log carries one line for the ending, not two.
#[test]
fn a_job_ending_that_arrives_during_a_fold_lands_after_the_summary_once() {
    let dir = Scratch::new("fold-job");
    let sid = "s-fold-job";
    clear_the_pen(sid);
    let db = dir.0.join("sessions.db");
    let (mut h, during) = folding(&dir, sid, false);
    let w = h.job_watchers().expect("a watcher set").clone();
    let (mut first, mut at_the_fold) = (false, false);
    *during.lock().unwrap() = Some(Box::new(move |summary| {
        // One job ends while a TURN runs - the shape a `[meanwhile]` heading is made for - and
        // another ends while the fold runs, which is the arrival this door exists for.
        if !summary && !first {
            first = true;
            w.queue_for_test(done_job("s-fold-job", "j51", "turned-end"));
        } else if summary && !at_the_fold {
            at_the_fold = true;
            w.queue_for_test(done_job("s-fold-job", "j52", "fold-end"));
        }
    }));
    // The rows the recorder writes, before the fold: undelivered, this daemon's.
    ended_in_the_store(&h, &db, sid, "j51", "turned-end");
    ended_in_the_store(&h, &db, sid, "j52", "fold-end");
    h.submit_operator("first").expect("the first turn runs");
    let _fold = h.compact().expect("the fold lands");

    let rows = stored_rows(&h);
    // The summary's harness facts list the job too; the notice's own handle is what is said once.
    let (at, times) = where_it_is(&rows, "fold-end · j52");
    assert_eq!(times, 1, "the ending is said once: {rows:#?}");
    let at = at.expect("the job ended during the fold and was never said after it");
    assert!(at > 0, "after the summary: {rows:#?}");
    assert!(
        rows[at].1.contains("j51"),
        "the two ends are one row: {}",
        rows[at].1
    );
    assert_eq!(
        rows[at].1.matches("[meanwhile]").count(),
        1,
        "one heading: {}",
        rows[at].1
    );
    assert!(
        rows[at].1.find("j51") < rows[at].1.find("j52"),
        "in the order they arrived: {}",
        rows[at].1
    );

    // One line in the delivery log for each ending.
    for handle in ["j51", "j52"] {
        let said = dir
            .records(sid)
            .into_iter()
            .filter(|r| r["handle"] == handle)
            .count();
        assert_eq!(said, 1, "one delivery, one line, for {handle}");
    }

    // And a wake after it says nothing about either job again.
    let _ = h.wake().expect("the wake runs");
    let rows = stored_rows(&h);
    for (handle, notice) in [("j51", "turned-end · j51"), ("j52", "fold-end · j52")] {
        assert_eq!(where_it_is(&rows, notice).1, 1, "said twice: {rows:#?}");
        let said = dir
            .records(sid)
            .into_iter()
            .filter(|r| r["handle"] == handle)
            .count();
        assert_eq!(said, 1, "logged twice: {handle}");
    }
}

/// A fold that does not land replaces nothing, so what arrived while it ran is still owed: the pen
/// holds it and the ordinary door says it once, in the conversation as it was.
#[test]
fn a_fold_that_fails_gives_what_it_held_back_to_the_conversation() {
    let dir = Scratch::new("fold-fails");
    let sid = "s-fold-fails";
    clear_the_pen(sid);
    let (mut h, during) = folding(&dir, sid, true);
    *during.lock().unwrap() = Some(Box::new(move |summary| {
        if summary {
            a_dm(sid, 2546, "is the branch landed?");
        }
    }));
    h.submit_operator("first").expect("the first turn runs");
    let was = h.transcript_id.clone();
    let out = h.compact();
    assert!(
        out.is_err(),
        "the summary turn failed, so the fold did not land"
    );
    assert_eq!(h.transcript_id, was, "a failed fold forks nothing");
    assert_eq!(
        crate::room::wake::waiting(sid),
        1,
        "held, not taken, and not lost"
    );
    assert!(
        !stored_rows(&h).iter().any(|(_, b)| b.contains("2546")),
        "nothing was said into a conversation that was not compacted"
    );

    // The next door says it, once, in the un-folded conversation.
    let _ = h.wake().expect("the wake runs");
    let rows = stored_rows(&h);
    assert_eq!(where_it_is(&rows, "#2546 from s-peer").1, 1, "{rows:#?}");
    assert_eq!(crate::room::wake::waiting(sid), 0, "taken once");
    assert_eq!(h.transcript_id, was, "still the conversation it was");
}

/// A row the store REFUSED is not a delivery the session has been told. Marking it said anyway
/// loses the result for good: the store holds neither the row nor an owed delivery, so nothing is
/// left to redeliver it. Left owed, a restart says it again.
#[test]
fn a_row_the_store_refused_leaves_the_delivery_owed() {
    let dir = Scratch::new("fold-unstored");
    let sid = "s-fold-unstored";
    clear_the_pen(sid);
    let db = dir.0.join("sessions.db");
    let (mut h, _during) = folding(&dir, sid, false);
    let w = h.job_watchers().expect("a watcher set").clone();
    w.queue_for_test(done_job(sid, "j61", "unstored-end"));
    ended_in_the_store(&h, &db, sid, "j61", "unstored-end");

    // The store refuses the write for the length of the door: the table is moved away and back,
    // which is the one way a fixture makes `persist` fail AFTER the row joined the conversation.
    let other = Store::open_private(&db).expect("a connection of its own");
    other
        .connection()
        .execute_batch("ALTER TABLE transcript_item RENAME TO transcript_item_away")
        .expect("the table moves away");
    h.say_what_the_fold_held();
    other
        .connection()
        .execute_batch("ALTER TABLE transcript_item_away RENAME TO transcript_item")
        .expect("the table comes back");

    // The row is in the conversation, and the session said the store has not got it.
    assert!(
        h.session
            .items
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("j61")),
        "the ending reached the conversation: {:#?}",
        h.session.items
    );
    assert!(
        h.hub.retained().iter().any(|e| matches!(
            &e.event,
            SessionEvent::Warning { code, .. } if code == "fork_unstored"
        )),
        "the refused store write was not said"
    );

    // And nothing has told the model: the store still owes the ending, so a restart says it again
    // rather than losing it.
    let store = Store::open(&db).expect("the store");
    let owed: Vec<String> = store
        .undelivered_jobs(sid)
        .expect("the session's owed jobs")
        .into_iter()
        .map(|j| j.handle)
        .collect();
    assert!(
        owed.contains(&"j61".to_string()),
        "the store says the ending was delivered, and it never kept the row: {owed:?}"
    );
}
