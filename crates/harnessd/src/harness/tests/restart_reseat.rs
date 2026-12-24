//! R412: a restart and a re-seat are ONE message, and a re-seat waits for the cache.
//!
//! After a daemon restart the first thing the model reads is the `[restart]` sentence, and a
//! session whose prompt moved then got a second opening row, the `[reseat]` one — two messages
//! for one moment, each of them message 0, and the conversation prefilled on a prompt it was
//! about to leave. And the cold prefill a re-seat costs is not owed when the endpoint that served
//! the conversation still holds it: R412 puts a warmth seam in front of the automatic re-seat.
//!
//! These tests hold the three claims: the restart turn carries both sentences in ONE row with ONE
//! prefill; a warm prefix is NOT re-ingested and raises one operator question instead; and a door
//! whose cache is gone coalesces as the re-seat always did.

use super::*;
use crate::prefix_cache::{PrefixCache, Reading, Remote, Warmth};
use letibot_tokencore::store::{Store, TodoBy, TodoItem, TodoStatus};
use letibot_tools::builtins::intent::{AskError, Questioner};

/// A prompt an older build composed and this one does not, so the stored prefix is stale the
/// moment this daemon opens the conversation again.
const OLD: &str = "You are an assistant an older build described, with that build's tools.";

/// A session no person sits at: `on_stale` is `Reseat` there (`one_shot` makes it unattended),
/// so these tests are about whether the automatic re-seat fires and how it is delivered, not
/// about who is asked. It is not the review queue's own session — a restart is never said for
/// that one, because nobody reads it.
const ID: &str = "s-restart-reseat-one-message";

/// The earlier daemon's stop, and the conversation's age. Both well outside the open window, so
/// the open reads as the restart of an idle session and not as a resume.
const STOPPED_AGO_MS: u64 = 120_000;
const IDLE_MS: u64 = 5 * 3_600_000;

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

/// What each round was SENT, as the model reads it: the prompt's system bytes and the rows under
/// them, one label each. One entry is one prefill, which is what R412 counts, and the rows are what
/// says ONE message carried both sentences rather than two.
/// One round: the system bytes it was sent with, and the labels of the rows under them.
type Rounds = Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

#[derive(Clone, Default)]
struct Sent(Rounds);

impl Sent {
    fn push(&self, system: &str, items: &[TranscriptItem]) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((system.to_string(), items.iter().map(row_label).collect()));
    }
    fn rounds(&self) -> Vec<(String, Vec<String>)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// One row as the model is sent it: a `User` row by its words, anything else by the kind the store
/// names it. Enough to tell the restart's message from a message of its own.
fn row_label(item: &TranscriptItem) -> String {
    match item {
        TranscriptItem::User { parts, .. } => {
            let text = parts
                .iter()
                .filter_map(|p| match p {
                    UserPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("user: {text}")
        }
        other => letibot_tokencore::store::item_kind(other).to_string(),
    }
}

struct Recorded {
    sent: Sent,
    /// `authority()`: the address the warmth question is put to, which is the door's own and not
    /// the daemon's — R468 is a session whose model a server on another box serves.
    door: String,
}

impl Recorded {
    fn new(sent: Sent) -> Recorded {
        Recorded {
            sent,
            door: "a fake provider".into(),
        }
    }
    /// The same door, reached at `door`: a server this test runs, in place of the daemon's own.
    fn at(sent: Sent, door: &str) -> Recorded {
        Recorded {
            sent,
            door: door.into(),
        }
    }
}

impl letibot_backend::MessagesBackend for Recorded {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "not-called"
    }
    fn authority(&self) -> String {
        self.door.clone()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.sent.push(req.system, req.items);
        Ok(letibot_backend::Completion {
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
        })
    }

    /// The door builds its own probe body, as a chat-completions door does — the session is not
    /// allowed to hand the probe a body of its own shaping. `serde_json` in the shape that builder
    /// produces: the seated prompt, the conversation's rows, and the template kwargs.
    fn probe_body(&self, req: &letibot_backend::TurnRequest<'_>) -> Option<String> {
        let mut messages: Vec<serde_json::Value> = vec![serde_json::json!({
            "role": "system",
            "content": req.system
        })];
        messages.push(serde_json::json!({"role": "user", "content": "what was asked"}));
        Some(
            serde_json::json!({
                "model": "not-called",
                "messages": messages,
                "tools": req.tools_json,
                "chat_template_kwargs": {"reasoning_effort": "high"}
            })
            .to_string(),
        )
    }
}

/// A session on `dir`'s store, opened with `system` as the base prompt when given, whose rounds
/// are recorded in the box handed back with it.
fn opened_recording(dir: &Scratch, id: &str, system: Option<&str>) -> (Harness, Sent) {
    opened_as(dir, id, system, true)
}

/// [`opened_recording`] for a session a person answers (`unattended: false`): it asks on a stale
/// prompt instead of re-seating by itself.
fn opened_as(dir: &Scratch, id: &str, system: Option<&str>, unattended: bool) -> (Harness, Sent) {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.store());
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    // Unattended: this is the case the automatic re-seat exists for.
    cfg.one_shot = unattended;
    if let Some(system) = system {
        cfg.system = system.into();
    }
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let sent = Sent::default();
    h.provider = Some(Box::new(Recorded::new(sent.clone())));
    (h, sent)
}

/// What a daemon that stopped leaves behind: its own life closed, the conversation older than the
/// restore window, and one row of the plan still owed — which is what makes the restart a TURN
/// and not a row nobody reads.
fn leave_a_restart(dir: &Scratch, id: &str) {
    let store = Store::open(&dir.store()).expect("the store the earlier daemon wrote");
    let now = letibot_sessionlog::event::now_ms();
    store
        .life_started("d-the-earlier-one", now - STOPPED_AGO_MS - 3_600_000)
        .expect("the earlier daemon began");
    store
        .life_stopped("d-the-earlier-one", now - STOPPED_AGO_MS)
        .expect("the earlier daemon stopped");
    store
        .put_todos(
            id,
            &[TodoItem {
                content: "finish the second half".into(),
                status: TodoStatus::Pending,
                by: TodoBy::Model,
                when: None,
                needs: Vec::new(),
            }],
        )
        .expect("the plan the stop left");
    // The conversation's clock goes back BEFORE the stop, so the open reads a session idle when
    // the daemon died rather than one cut off mid-work.
    let at = (now - IDLE_MS) as i64;
    let conn = store.connection();
    conn.execute("UPDATE session SET created_at = ?2 WHERE id = ?1", (id, at))
        .expect("the session is dated");
    // Rows are append-only in SQL; the next open recreates the trigger.
    conn.execute("DROP TRIGGER IF EXISTS transcript_item_no_update", ())
        .expect("the trigger is lifted");
    conn.execute(
        "UPDATE transcript_item SET created_at = ?2 WHERE transcript_id IN \
         (SELECT id FROM transcript WHERE session_id = ?1)",
        (id, at),
    )
    .expect("its rows are dated");
}

/// The text of every `User` row, in order, as the model reads it.
fn user_rows(h: &Harness) -> Vec<(letibot_transcript::Speaker, String)> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { speaker, parts } => {
                let text = parts
                    .iter()
                    .filter_map(|p| match p {
                        UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some((speaker.clone(), text))
            }
            _ => None,
        })
        .collect()
}

/// The rows this session said to itself: the restart sentence and the re-seat are both the
/// session's own voice, and the operator's words are a different speaker.
fn session_rows(h: &Harness) -> Vec<String> {
    user_rows(h)
        .into_iter()
        .filter(|(s, _)| *s == letibot_transcript::Speaker::Agent)
        .map(|(_, t)| t)
        .collect()
}

fn warned(h: &Harness, code: &str) -> Vec<String> {
    h.hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

/// The restart turn a moved prompt owes: the restart sentence and the re-seat in ONE model-facing
/// message, and ONE prefill of the conversation onto the new prompt. This is the operator's case:
/// the notice moved message 0, then the re-seat moved it again.
#[test]
fn a_restart_onto_a_moved_prompt_says_restart_and_reseat_in_one_message() {
    let dir = Scratch::new("restart-reseat-one-message");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    // The cache went with the daemon that filled it — the reading that makes the re-seat the right
    // answer, named by the replica that said so.
    let door = Arc::new(StubDoor::new(Reading {
        warmth: Warmth::Gone,
        replica: Some("darwin-1".into()),
        heard: None,
        cause: None,
    }));
    h.prefix_cache = Some(door.clone());
    assert!(
        h.prefix.system.contains("an older build described"),
        "the conversation is still on the prompt the earlier daemon composed: {:?}",
        h.prefix.system
    );

    let notice = h.restore_after_restart().expect("a restart is said");
    assert!(
        notice.starts_with("[restart] The daemon restarted"),
        "{notice}"
    );
    assert_eq!(h.restart_notices, vec![notice.clone()], "the turn is owed");

    h.wake().expect("the wake runs").expect("a turn ran");

    // ONE model-facing message: the restart lines and the re-seat in the same row, the restart
    // first because it is why the turn opened.
    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(said[0].starts_with("[restart] "), "{}", said[0]);
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides the restart row instead of opening a message of its own: {}",
        said[0]
    );

    // One prefill: ONE round, on the re-ingested prompt, carrying the opening as ONE row.
    let rounds = sent.rounds();
    assert_eq!(rounds.len(), 1, "one reprefill: {rounds:?}");
    assert!(
        !rounds[0].0.contains("an older build described"),
        "the round went out on the current prompt"
    );
    let rows = &rounds[0].1;
    let opening: Vec<&String> = rows.iter().filter(|r| r.contains("[restart] ")).collect();
    assert_eq!(
        opening.len(),
        1,
        "the model is sent one restart row: {rows:#?}"
    );
    assert!(
        opening[0].contains("[reseat] "),
        "both sentences ride that one row: {}",
        opening[0]
    );
    assert!(
        !rows.iter().any(|r| r.starts_with("user: [reseat] ")),
        "and the re-seat opens no message of its own: {rows:#?}"
    );
    // And the prefix moved exactly once, onto the prompt this daemon seats.
    assert_eq!(
        warned(&h, "reseated").len(),
        1,
        "{:?}",
        warned(&h, "reseated")
    );
    assert!(
        !h.prefix.system.contains("an older build described"),
        "the conversation is on the current prompt now: {:?}",
        h.prefix.system
    );
    // The door was asked ONCE, and the row that says the prompt moved carries the verdict it was
    // made on and the replica that gave it. A `Gone` that turns out to have been wrong is then
    // checkable against the fleet instead of being a re-seat nobody can explain.
    assert_eq!(door.times_asked(), 1, "one question, not one per round");
    let line = &warned(&h, "reseated")[0];
    assert!(line.contains("nothing holds the prompt"), "{line}");
    assert!(line.contains("darwin-1"), "which replica answered: {line}");
}

/// A door with a reading of its own, and what it was asked with. R412's whole subject is what a
/// reading does to the re-seat, so the reading is the test's to set; the count says it was asked ONCE
/// and not once per turn, and the bodies say the question carried the session's own request body
/// rather than one the harness shaped for it.
#[derive(Clone)]
struct StubDoor {
    reading: Reading,
    asked: Arc<std::sync::atomic::AtomicUsize>,
    bodies: Arc<std::sync::Mutex<Vec<Option<String>>>>,
}

impl StubDoor {
    fn new(reading: Reading) -> StubDoor {
        StubDoor {
            reading,
            asked: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            bodies: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
    fn times_asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn bodies(&self) -> Vec<Option<String>> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl PrefixCache for StubDoor {
    fn probe(&self, body: &mut dyn FnMut() -> Option<String>) -> Reading {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(body());
        self.reading.clone()
    }
    fn describe(&self) -> String {
        "a stub door".into()
    }
}

/// A head that answers with one fixed verdict and keeps the questions it was put. R412 turns on
/// this answer: a yes spends the cold prefill, a no keeps the prompt, and nothing at all is a no.
struct StubHead {
    answer: std::result::Result<(QuestionAnswer, String), AskError>,
    asked: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Questioner for StubHead {
    fn ask(&self, q: &Question) -> std::result::Result<(QuestionAnswer, String), AskError> {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(q.text.clone());
        self.answer.clone()
    }
    fn describe(&self) -> String {
        "a stub head".into()
    }
}

/// Attach `answer` as this session's head, and hand back the questions it was put.
fn install_head(
    h: &mut Harness,
    answer: std::result::Result<(QuestionAnswer, String), AskError>,
) -> Arc<std::sync::Mutex<Vec<String>>> {
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    *h.question_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(StubHead {
        answer,
        asked: asked.clone(),
    }));
    asked
}

/// The warm reading the case turns on: every token of the prompt, held in vram, on the replica the
/// router would send the next round to.
fn held_in_vram() -> Reading {
    Reading {
        warmth: Warmth::Warm {
            held: 4000,
            asked: 4000,
            tier: "vram".into(),
        },
        replica: Some("darwin-2".into()),
        heard: Some(crate::prefix_cache::Heard {
            tier: "vram".into(),
            tokens: 4000,
            prompt_tokens: 4000,
            reuse_tokens: None,
            best_lcp_tokens: None,
            f_keep: None,
            would_restore: None,
        }),
        cause: None,
    }
}

/// R473: a disk entry the server says its launch path WOULD restore, at the depth it would reuse —
/// 158 of 208 tokens. It is the cheap path now, so it holds a re-seat back the way a vram hit does.
fn held_on_a_disk_a_restore_would_work() -> Reading {
    Reading {
        warmth: Warmth::Warm {
            held: 158,
            asked: 208,
            tier: "disk".into(),
        },
        replica: Some("http://127.0.0.1:8180".into()),
        heard: Some(crate::prefix_cache::Heard {
            tier: "disk".into(),
            tokens: 158,
            prompt_tokens: 208,
            reuse_tokens: Some(158),
            best_lcp_tokens: Some(158),
            f_keep: Some(0.678),
            would_restore: Some(true),
        }),
        cause: None,
    }
}

/// A hit in a tier that must be restored before the next request reads it: `peer` is another
/// replica's record of a prompt, so this one has to copy it in before it can resume from it — and
/// this door is an older one, which says nothing about whether that restore would work.
fn held_on_a_peer() -> Reading {
    Reading {
        warmth: Warmth::Warm {
            held: 158,
            asked: 208,
            tier: "peer".into(),
        },
        replica: Some("http://127.0.0.1:8181".into()),
        heard: Some(crate::prefix_cache::Heard {
            tier: "peer".into(),
            tokens: 158,
            prompt_tokens: 208,
            reuse_tokens: None,
            best_lcp_tokens: None,
            f_keep: None,
            would_restore: None,
        }),
        cause: None,
    }
}

/// R412(b): the server still holds the conversation's prompt, so the restart sentence goes out
/// ALONE and the operator is asked. One question, no re-ingest, and the turn runs on the prompt the
/// server holds — the cold prefill is not spent on the daemon's own say-so.
#[test]
fn a_warm_prompt_goes_out_alone_and_asks_the_operator_once() {
    let dir = Scratch::new("restart-reseat-warm");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    let door = StubDoor::new(held_in_vram());
    h.prefix_cache = Some(Arc::new(door.clone()));
    // Their no: keep the prompt.
    let questions = install_head(
        &mut h,
        Ok((QuestionAnswer::choosing(1), "human:dead".into())),
    );

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    // One message, and the re-seat is not in it because none ran.
    let said = session_rows(&h);
    assert_eq!(
        said.len(),
        1,
        "the restart sentence goes out alone: {said:#?}"
    );
    assert!(said[0].starts_with("[restart] "), "{}", said[0]);
    assert!(
        !said[0].contains("[reseat]"),
        "nothing was re-seated: {}",
        said[0]
    );

    // Asked once — the door and the operator each hear the question one time.
    assert_eq!(door.times_asked(), 1, "the door is asked once");
    let asked = questions.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(asked.len(), 1, "one question, not one per turn: {asked:?}");
    assert!(
        asked[0].contains("4000 of 4000"),
        "the reading is said: {:?}",
        asked[0]
    );
    assert!(
        asked[0].contains("darwin-2"),
        "and which replica holds it: {:?}",
        asked[0]
    );
    // What the door was asked WITH: the body the next round would post, from the backend that would
    // post it — the seated prompt and the conversation's rows and template kwargs, not a body this
    // file shaped. The router's answer is about the bytes it is given.
    let bodies = door.bodies();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let body = bodies[0].as_deref().unwrap_or_default();
    assert!(
        body.contains("chat_template_kwargs"),
        "the round's own chat-completions body: {body}"
    );
    assert!(
        body.contains("an older build described"),
        "the prompt whose warmth is asked, not the one this build would seat: {body}"
    );
    assert_eq!(
        warned(&h, "reseat_cache_kept").len(),
        1,
        "{:?}",
        warned(&h, "reseat_cache_kept")
    );
    assert!(
        warned(&h, "reseat_cache_kept")[0].contains("darwin-2"),
        "the record says which replica was warm: {:?}",
        warned(&h, "reseat_cache_kept")
    );
    assert!(warned(&h, "reseated").is_empty(), "and no re-seat happened");

    // The round went out on the prompt the server holds: no cold prefill was bought.
    let rounds = sent.rounds();
    assert_eq!(rounds.len(), 1, "one round: {rounds:?}");
    assert!(
        rounds[0].0.contains("an older build described"),
        "the warm prompt is the one spoken: {:?}",
        rounds[0].0
    );
    assert!(
        h.prefix.system.contains("an older build described"),
        "and the conversation stays on it"
    );
}

/// R473: the door now answers for the REAL launch path, so a `disk` entry it says it would restore is
/// the cheap path — R469's vram/ram restriction held only while the tier was all a reply could say.
/// The restart sentence goes out alone and the operator is asked, exactly as for a resident hit.
#[test]
fn a_disk_hit_the_server_would_restore_holds_the_reseat_back() {
    let dir = Scratch::new("restart-reseat-restorable-disk");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    let door = StubDoor::new(held_on_a_disk_a_restore_would_work());
    h.prefix_cache = Some(Arc::new(door.clone()));
    // Their no: keep the prompt.
    let questions = install_head(
        &mut h,
        Ok((QuestionAnswer::choosing(1), "human:dead".into())),
    );

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert_eq!(
        said.len(),
        1,
        "the restart sentence goes out alone: {said:#?}"
    );
    assert!(
        !said[0].contains("[reseat]"),
        "nothing was re-seated: {}",
        said[0]
    );
    assert_eq!(sent.rounds().len(), 1, "no cold prefill was bought");
    assert_eq!(door.times_asked(), 1, "the door is asked once");
    let asked = questions.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(asked.len(), 1, "one question, not one per turn: {asked:?}");
    assert!(
        asked[0].contains("158 of 208"),
        "the reading a restore would land on is said: {:?}",
        asked[0]
    );
    assert_eq!(
        warned(&h, "reseat_cache_kept").len(),
        1,
        "{:?}",
        warned(&h, "reseat_cache_kept")
    );
    assert!(warned(&h, "reseated").is_empty(), "and no re-seat happened");
}

/// R412(b, the yes): the operator chose to re-seat anyway. The asking turn does not spend the
/// prefill — their answer arrives while it is opening — and the NEXT turn moves the conversation,
/// without the question being put a second time.
#[test]
fn a_warm_prompt_and_a_yes_reseats_the_next_turn_and_asks_once() {
    let dir = Scratch::new("restart-reseat-approved");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    let door = StubDoor::new(held_in_vram());
    h.prefix_cache = Some(Arc::new(door.clone()));
    // Their yes: re-seat, cold prefill and all.
    let questions = install_head(
        &mut h,
        Ok((QuestionAnswer::choosing(0), "human:dead".into())),
    );

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    assert!(
        h.prefix.system.contains("an older build described"),
        "the turn that asks spends nothing: {:?}",
        h.prefix.system
    );
    assert_eq!(
        warned(&h, "reseat_cache_approved").len(),
        1,
        "{:?}",
        warned(&h, "reseat_cache_approved")
    );
    assert!(warned(&h, "reseated").is_empty(), "not on this turn");

    // The next turn acts on their answer, and does not ask again.
    h.submit_operator("second").expect("the next turn runs");
    assert!(
        !h.prefix.system.contains("an older build described"),
        "moved onto the prompt this daemon seats: {:?}",
        h.prefix.system
    );
    assert_eq!(
        warned(&h, "reseated").len(),
        1,
        "{:?}",
        warned(&h, "reseated")
    );
    let asked = questions.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(asked.len(), 1, "the question is put once: {asked:?}");
    // On a turn with no restart sentence the re-seat's own row opens as it always did.
    let said = session_rows(&h);
    assert!(
        said.last().is_some_and(|t| t.starts_with("[reseat] ")),
        "the re-seat opens the turn it ran on: {said:#?}"
    );
    let rounds = sent.rounds();
    assert!(
        !rounds[rounds.len() - 1]
            .0
            .contains("an older build described"),
        "the last round went out on the current prompt: {:?}",
        rounds[rounds.len() - 1].0
    );
    // The door is asked once for the moved prompt — the turn that asked, not the one that acted on
    // the answer.
    assert_eq!(
        door.times_asked(),
        1,
        "their answer is kept; the door is not asked twice"
    );
}

/// R412(b, nobody to ask): warm, and the session has no head. No yes is no — the prompt is kept,
/// the restart goes out alone, and the fact is filed as a warning rather than a question raised on
/// a log nobody reads.
#[test]
fn a_warm_prompt_with_no_head_keeps_the_prompt_and_says_so() {
    let dir = Scratch::new("restart-reseat-no-head");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    let door = StubDoor::new(held_in_vram());
    h.prefix_cache = Some(Arc::new(door.clone()));
    // No head is installed: `question_slot` is empty for a session nobody is attached to.

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    assert_eq!(
        warned(&h, "reseat_cache_unasked").len(),
        1,
        "{:?}",
        warned(&h, "reseat_cache_unasked")
    );
    assert!(
        warned(&h, "reseat_cache_kept").is_empty(),
        "nobody said keep"
    );
    assert!(
        warned(&h, "reseated").is_empty(),
        "and nothing was re-seated"
    );
    assert!(
        h.prefix.system.contains("an older build described"),
        "the prompt the server holds is kept"
    );
    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one message, the restart's: {said:#?}");
    assert!(!said[0].contains("[reseat]"), "{}", said[0]);
    assert_eq!(sent.rounds().len(), 1, "one round, on the prompt it was on");
    // Asked the door, found nobody to ask, and did not go round the door again on the next turn of
    // the same moved prompt.
    assert_eq!(door.times_asked(), 1, "one question per moved prompt");
    assert!(
        warned(&h, "reseat_cache_unasked")[0].contains("darwin-2"),
        "the record says what was held, and by whom: {:?}",
        warned(&h, "reseat_cache_unasked")
    );
}

/// R412(c): a door that cannot say. `Unknown` is treated as `Gone` — the session does what it did
/// before this seam existed, folded into one message — but it is not allowed to raise a question
/// nobody can answer the reading of.
#[test]
fn a_door_that_cannot_say_coalesces_and_asks_nothing() {
    let dir = Scratch::new("restart-reseat-unknown");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    h.prefix_cache = Some(Arc::new(StubDoor::new(Reading {
        warmth: Warmth::Unknown,
        replica: None,
        heard: None,
        cause: Some("the door answered no `best` object".into()),
    })));
    let questions = install_head(&mut h, Err(AskError::NoHead("unused".into())));

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides it: {}",
        said[0]
    );
    assert_eq!(
        warned(&h, "reseated").len(),
        1,
        "{:?}",
        warned(&h, "reseated")
    );
    assert_eq!(sent.rounds().len(), 1, "one reprefill");
    assert!(
        questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "an unknown reading raises no question: the re-seat is the answer"
    );
}

/// R469: a hit that has to be restored is not a prompt the next request reads. The rule came from a
/// restart whose probe read `peer, 158 of 208` — a small body the replica did hold, while the
/// request that followed it was a full cold prefill — so a Warm reading outside the replica's own
/// memory must not hold the re-seat back: it is folded into the restart turn, and the row says why.
/// (R470 corrected the reading of that probe: the endpoint counts the body it is given, and what the
/// restart's own body got was a 400, not a constant. R473 then had the endpoint say what a restore
/// would keep, and that answer is what decides when it is there — this door is one that does not
/// say, which is the shape the tier rule is kept for.)
#[test]
fn a_hit_that_has_to_be_restored_is_folded_into_the_restart_turn() {
    let dir = Scratch::new("restart-reseat-peer");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    let door = StubDoor::new(held_on_a_peer());
    h.prefix_cache = Some(Arc::new(door.clone()));
    let questions = install_head(&mut h, Err(AskError::NoHead("unused".into())));

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides it: {}",
        said[0]
    );
    assert_eq!(sent.rounds().len(), 1, "one prefill, not two");
    assert!(
        warned(&h, "reseat_cache_kept").is_empty(),
        "no prompt was kept"
    );
    assert!(
        warned(&h, "reseat_cache_unasked").is_empty(),
        "and nobody was asked"
    );
    let line = &warned(&h, "reseated")[0];
    assert!(line.contains("held in peer"), "{line}");
    assert!(
        line.contains("a restore can miss"),
        "the row says why the reading did not hold it back: {line}"
    );
    assert!(
        questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "a hit that is not resident raises no question"
    );
}

/// R469, the asking path: a session a person answers does not keep a stale prompt for a hit that
/// has to be restored either — the turn it prefills is the one the re-seat rides, and no card is
/// left behind for a cache that is not where the next request reads it.
#[test]
fn an_asking_session_folds_a_restored_hit_into_the_restart() {
    let dir = Scratch::new("restart-reseat-ask-peer");
    let mut h = opened_as(&dir, ID, Some(OLD), false);
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_as(&dir, ID, None, false);
    assert_eq!(h.cfg.on_stale(), crate::config::OnStale::Ask);
    h.prefix_cache = Some(Arc::new(StubDoor::new(held_on_a_peer())));
    let questions = install_head(&mut h, Err(AskError::NoHead("unused".into())));

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides it: {}",
        said[0]
    );
    assert_eq!(sent.rounds().len(), 1, "one prefill, not two");
    assert!(
        questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "a restore is not a reason to leave a card up"
    );
}

/// R412(c, the door we do not run): a metered provider's cache is not ours to ask, which is `Gone`
/// — so the restart turn coalesces exactly as it did before the seam existed.
#[test]
fn a_provider_door_coalesces_without_asking() {
    let dir = Scratch::new("restart-reseat-remote-door");
    let mut h = opened_recording(&dir, ID, Some(OLD));
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_recording(&dir, ID, None);
    h.prefix_cache = Some(Arc::new(Remote));
    let questions = install_head(&mut h, Err(AskError::NoHead("unused".into())));

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides it: {}",
        said[0]
    );
    assert_eq!(
        warned(&h, "reseated").len(),
        1,
        "{:?}",
        warned(&h, "reseated")
    );
    assert_eq!(sent.rounds().len(), 1, "one reprefill");
    assert!(
        questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "a cache we cannot ask raises no question"
    );
}

/// A session that asks re-seats by itself when the server it runs has nothing cached: the restart
/// turn prefills the whole conversation anyway, so the re-seat rides it instead of costing a
/// second prefill after the card.
#[test]
fn an_asking_session_reseats_onto_a_cold_cache_with_the_restart() {
    let dir = Scratch::new("restart-reseat-ask-cold");
    let mut h = opened_as(&dir, ID, Some(OLD), false);
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_as(&dir, ID, None, false);
    assert_eq!(h.cfg.on_stale(), crate::config::OnStale::Ask);
    let door = StubDoor::new(Reading {
        warmth: Warmth::Gone,
        replica: Some("darwin-0".into()),
        heard: None,
        cause: None,
    });
    h.prefix_cache = Some(Arc::new(door.clone()));

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides it: {}",
        said[0]
    );
    assert_eq!(sent.rounds().len(), 1, "one prefill");
}

/// ...and keeps the old prompt, leaving the card to the person, when the cache is warm.
#[test]
fn an_asking_session_keeps_a_warm_prompt_for_the_card() {
    let dir = Scratch::new("restart-reseat-ask-warm");
    let mut h = opened_as(&dir, ID, Some(OLD), false);
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, _sent) = opened_as(&dir, ID, None, false);
    let door = StubDoor::new(held_in_vram());
    h.prefix_cache = Some(Arc::new(door.clone()));

    h.restore_after_restart().expect("a restart is said");
    h.wake().expect("the wake runs").expect("a turn ran");

    let said = session_rows(&h);
    assert!(
        said.iter().all(|r| !r.contains("[reseat] ")),
        "no re-seat: {said:#?}"
    );
    assert!(warned(&h, "reseated").is_empty());
}

/// A server on another box, as darwin was on R468's Mac: it takes the request and answers `404`,
/// because R412's probe endpoint is not deployed on it. That reading is `Unknown` — nobody could
/// say — and what was asked is kept, so the test can name the address and the body it heard.
fn a_server_that_cannot_say() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port of its own");
    let at = listener.local_addr().expect("its address").to_string();
    let asked: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let record = asked.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for c in listener.incoming() {
            let Ok(mut c) = c else { return };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            let mut len = 0usize;
            while c.read_exact(&mut byte).is_ok() {
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    let text = String::from_utf8_lossy(&head).into_owned();
                    len = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split(':').nth(1))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break;
                }
            }
            let mut body = vec![0u8; len];
            let _ = c.read_exact(&mut body);
            record
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!(
                    "{} | {}",
                    String::from_utf8_lossy(&head).lines().next().unwrap_or(""),
                    String::from_utf8_lossy(&body)
                ));
            let _ = c.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (at, asked)
}

/// R468 (mac1 #4302): the first turn after a daemon restarted onto a session whose model a server
/// on ANOTHER box serves, at an address with no probe endpoint. The server's cache was gone with
/// its own restart, but it cannot be asked, and a reading nobody could make is not a prompt the
/// server holds — so the restart row carries the re-seat and the conversation is prefilled once.
#[test]
fn a_restart_on_a_door_that_cannot_say_coalesces_with_no_card() {
    let dir = Scratch::new("restart-reseat-door-cannot-say");
    let mut h = opened_as(&dir, ID, Some(OLD), false);
    h.0.submit_operator("first").expect("the earlier turn runs");
    drop(h);
    leave_a_restart(&dir, ID);

    let (mut h, sent) = opened_as(&dir, ID, None, false);
    assert_eq!(
        h.cfg.on_stale(),
        crate::config::OnStale::Ask,
        "a person's session: the card's own path"
    );
    let (at, asked) = a_server_that_cannot_say();
    h.provider = Some(Box::new(Recorded::at(sent.clone(), &at)));
    let questions = install_head(&mut h, Err(AskError::NoHead("unused".into())));
    assert!(
        h.session_registry.stale_prefix(ID).is_some(),
        "the open raises the card: a prompt that moves mid-life is the operator's to answer"
    );

    h.restore_after_restart().expect("a restart is said");
    // The turn this restart opens re-seats on its own, so the card is withdrawn before it can be
    // answered: an alt-r on it re-seats a prompt that is current by then — a second prefill (#4302).
    assert_eq!(
        h.session_registry.stale_prefix(ID),
        None,
        "no stale-prefix card survives the restart announcement"
    );

    h.wake().expect("the wake runs").expect("a turn ran");

    // ONE message: the restart's, with the re-seat as its second paragraph.
    let said = session_rows(&h);
    assert_eq!(said.len(), 1, "one opening message: {said:#?}");
    assert!(said[0].starts_with("[restart] "), "{}", said[0]);
    assert!(
        said[0].contains("[reseat] "),
        "the re-seat rides the restart row: {}",
        said[0]
    );
    // ...on ONE prefill.
    assert_eq!(sent.rounds().len(), 1, "one prefill: {:?}", sent.rounds());
    // The question went to the DOOR's address — the box the model is served from — with the prompt
    // whose warmth it asks about, and the row records that nobody answered it.
    let asked = asked.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        asked
            .iter()
            .any(|r| r.starts_with("POST /v1/cache/probe HTTP/1.1")),
        "the door on the other box was asked: {asked:#?}"
    );
    assert!(
        asked.iter().any(|r| r.contains("an older build described")),
        "with the prompt the conversation is on: {asked:#?}"
    );
    let line = warned(&h, "reseated");
    assert_eq!(line.len(), 1, "{line:?}");
    assert!(line[0].contains("could not be asked"), "{line:?}");
    // Nobody was put the question, and no answer was taken as a no.
    assert!(
        questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "a reading of nothing raises no question: the re-seat is the answer"
    );
    assert!(
        warned(&h, "reseat_cache_kept").is_empty(),
        "{:#?}",
        warned(&h, "reseat_cache_kept")
    );
    assert!(warned(&h, "reseat_cache_unasked").is_empty());
}
