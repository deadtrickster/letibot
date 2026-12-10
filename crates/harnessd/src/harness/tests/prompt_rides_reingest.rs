//! R442: a prompt sent while the session re-prefills rides the reprefill.
//!
//! A re-ingest carries the whole conversation onto a prompt the server has to read from the
//! beginning, and it holds this session's worker for its whole length. What the operator typed
//! during it used to wait in the queue lane and open a turn of its own once the carry landed - a
//! second prefill of the same conversation, and the operator waiting through an answer to the
//! question they had already moved past. These three tests hold the three claims of the fix: the
//! prompt rides the one prefill and there is ONE turn; its row is not left sitting in the queue
//! lane; and a carry that fails leaves it pending, said once, never doubled.

use super::*;
use letibot_sessionlog::{CommandKind, PromptDelivery, protocol::Caps};

/// A prompt an earlier build composed and this one does not, so the stored prefix is stale the
/// moment the next turn is got ready: that is the door a re-ingest walks.
const OLD: &str = "You are an assistant an older build described, with that build's tools.";

/// A scratch directory that removes itself, and the store inside it.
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

/// What each round was SENT: the prompt's system bytes and the labels of the rows under them. One
/// entry is one prefill - the count R442 is about.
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

/// One row as the model is sent it: a `User` row by its words, anything else by its kind.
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

struct Recorded(Sent);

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
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0.push(req.system, req.items);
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
}

/// A session on `dir`'s store whose rounds are recorded, opened on the CURRENT prompt: the caller
/// makes it stale afterwards, which is what makes the next turn carry the conversation.
fn opened_recording(dir: &Scratch, id: &str) -> (Harness, Sent) {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.store());
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    // Unattended: `on_stale` is `Reseat`, so the automatic re-ingest is what runs.
    cfg.one_shot = true;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let sent = Sent::default();
    h.provider = Some(Box::new(Recorded(sent.clone())));
    (h, sent)
}

/// A prompt from a head, on the lane the operator's Enter types it with.
fn send(hub: &Arc<Hub>, id: &str, text: &str, delivery: PromptDelivery) {
    let head = hub.attach("tui", "dead@lab2x1", Caps::default(), 0);
    hub.submit(
        &head.head_id,
        id,
        0,
        CommandKind::Prompt {
            text: text.into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery,
        },
    );
}

/// The turn's opening rows as text, so a test can point at the row it means.
fn user_texts(h: &Harness) -> Vec<String> {
    h.session
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => parts.iter().find_map(|p| match p {
                UserPart::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

/// One warning's detail, by code, and how many times it was said.
fn said(h: &Harness, code: &str) -> Vec<String> {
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

/// A session with history and a prompt this daemon no longer composes: the state a turn is taken
/// in when the conversation has to be carried onto the current prompt.
fn stale_after_one_turn(dir: &Scratch, id: &str) -> (Harness, Sent) {
    let (mut h, sent) = opened_recording(dir, id);
    h.submit_operator("what was the build status?")
        .expect("the first turn runs");
    assert_eq!(
        sent.rounds().len(),
        1,
        "one turn, one prefill to start from"
    );
    // The prompt moves: the next turn's `auto_reseat_before_turn` carries the conversation.
    h.base_system = OLD.into();
    (h, sent)
}

/// The finding: a prompt sent while the session re-prefills is read in the SAME prefill, and the
/// turn that follows the carry is the prompt's turn. Before R442 it waited in the queue lane and
/// opened a turn of its own, so the conversation was prefilled twice and the operator waited
/// through an answer to the previous question first.
#[test]
fn a_prompt_sent_during_a_re_seat_rides_the_one_prefill() {
    let dir = Scratch::new("r442-rides-the-prefill");
    let (mut h, sent) = stale_after_one_turn(&dir, "s-r442-rides");

    // The operator sends this while the carry is running: nothing can hear it yet.
    send(
        &h.hub,
        "c1",
        "also check the flaky test",
        PromptDelivery::Steer,
    );
    h.submit_operator("and the changelog?")
        .expect("the turn runs");

    // ONE prefill for the turn: the re-ingest's cold pass read both messages. A second round here
    // is the old shape - the prompt arriving after the carry got its own turn.
    let rounds = sent.rounds();
    assert_eq!(rounds.len(), 2, "one turn, one prefill: {rounds:?}");
    let rows = &rounds[1].1;
    assert!(
        rows.iter().any(|r| r.contains("and the changelog?")),
        "the turn's own prompt is there: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.contains("also check the flaky test")),
        "the prompt sent DURING the reprefill is in the SAME prefill: {rows:?}"
    );
    // And it is the LAST thing the model reads: the turn's answer starts at the end of it.
    assert!(
        rows.last()
            .is_some_and(|r| r.contains("also check the flaky test")),
        "the riding prompt is on top, not behind the turn's own words: {rows:?}"
    );
    assert!(
        !h.hub.has_queued_prompt(),
        "nothing is left in the queue lane behind the prefill"
    );
}

/// The row, not the queue mark: a prompt that rode is in the record as sent - one row, in the
/// order it was typed, before any of the turn's output - and the queue lane no longer holds it, so
/// every head draws it as a message that went rather than one waiting its turn.
#[test]
fn a_prompt_that_rode_is_in_the_record_and_not_in_the_queue_lane() {
    let dir = Scratch::new("r442-row-not-queued");
    let (mut h, _sent) = stale_after_one_turn(&dir, "s-r442-row-not-queued");

    send(
        &h.hub,
        "c1",
        "also check the flaky test",
        PromptDelivery::Steer,
    );
    assert!(
        h.hub.has_queued_prompt(),
        "the premise: it is waiting when the reprefill starts"
    );
    h.submit_operator("and the changelog?")
        .expect("the turn runs");

    let texts = user_texts(&h);
    let rode: Vec<&String> = texts
        .iter()
        .filter(|t| t.contains("also check the flaky test"))
        .collect();
    assert_eq!(rode.len(), 1, "ONE row for one event: {texts:?}");
    let at = texts
        .iter()
        .position(|t| t.contains("also check the flaky test"))
        .expect("the row is in the record");
    let opened = texts
        .iter()
        .position(|t| t.contains("and the changelog?"))
        .expect("the turn's prompt is in the record");
    assert!(
        at > opened,
        "the turn's own words come first, then what arrived beside them: {texts:?}"
    );
    // The queue lane is empty: a head has nothing left to mark `queued`.
    assert!(
        !h.hub.has_queued_prompt(),
        "the row landed, so no head marks it queued behind the re-seat"
    );
    assert!(
        h.hub.try_command().is_none(),
        "and nothing waits for the worker"
    );
}

/// A carry that fails has re-seated nothing, so the prompt it had taken stays pending and is said
/// once. It is not written into a transcript that does not exist, and it is not left both in the
/// record and on the lane - which would be the operator's message answered twice.
#[test]
fn a_failed_re_seat_keeps_the_prompt_pending_and_says_it_once() {
    let dir = Scratch::new("r442-failed-carry");
    let (mut h, sent) = stale_after_one_turn(&dir, "s-r442-failed-carry");

    send(
        &h.hub,
        "c1",
        "also check the flaky test",
        PromptDelivery::Steer,
    );
    // The carry fails, and it fails AFTER the lane was drained: the conversation no longer fits in
    // front of the window verbatim, which is the commonest way a re-ingest refuses and the one that
    // changes nothing at all. With no provider to count it, the fit is measured in this box's own
    // ledger - the fixture has no vocabulary, so bytes - against a window that cannot hold them.
    h.provider = None;
    h.cfg.context_window = Some(1);
    let out = h.reingest();
    assert!(out.is_err(), "a carry that cannot fit refuses");

    // Pending, once: the worker still has it, and only it.
    let first = h.hub.try_command();
    assert!(
        matches!(&first.map(|c| c.kind), Some(CommandKind::Prompt { text, .. }) if text == "also check the flaky test"),
        "the prompt is still queued after a failed re-seat"
    );
    assert!(
        h.hub.try_command().is_none(),
        "and it is queued exactly once"
    );
    // Not written: the transcript this session speaks has no row of it, so running it later cannot
    // double it.
    assert!(
        !user_texts(&h)
            .iter()
            .any(|t| t.contains("also check the flaky test")),
        "a carry that failed wrote nothing: {:?}",
        user_texts(&h)
    );
    // Said once, in one sentence, so the operator knows the message is still coming.
    let kept = said(&h, "reseat_prompts_kept");
    assert_eq!(
        kept.len(),
        1,
        "one sentence about the kept prompt: {kept:?}"
    );
    assert!(
        kept[0].contains("still queued"),
        "and it says what happens next: {}",
        kept[0]
    );
    // The prompt is not lost to a second prefill either: nothing reached the model.
    assert_eq!(
        sent.rounds().len(),
        1,
        "no round was spent on the failed carry"
    );
}

/// The `/reseat` verb on its own, with a prompt waiting: the carry IS the whole act, so the prompt
/// goes into it. Before R442 the carry moved the conversation and left the prompt on the lane for
/// the worker to come back round for - a turn of its own, after the carry, reading again everything
/// the carry had just written. This is the shape the head's `queued behind re-seating` mark was
/// drawn for, and the shape that mark could only ever apologise for.
#[test]
fn the_re_seat_verb_takes_the_prompt_with_it() {
    let dir = Scratch::new("r442-reseat-verb");
    let (mut h, sent) = stale_after_one_turn(&dir, "s-r442-reseat-verb");
    send(
        &h.hub,
        "c1",
        "also check the flaky test",
        PromptDelivery::Steer,
    );
    h.reingest()
        .expect("the conversation still fits, so the carry lands");
    // The row is in the carried conversation NOW, not after another turn.
    let texts = user_texts(&h);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("also check the flaky test")),
        "the carry wrote the prompt that arrived during it: {texts:?}"
    );
    assert!(
        texts
            .last()
            .is_some_and(|t| t.contains("also check the flaky test")),
        "and it is the LAST row of the body it wrote, so the next turn starts generating at the \
         answer to this question: {texts:?}"
    );
    assert!(
        !h.hub.has_queued_prompt(),
        "nothing is left on the lane to open a turn of its own"
    );
    // The carry itself asked the model for nothing: it is one write of the conversation, and the
    // prompt that rode it costs no more than the row it is.
    assert_eq!(
        sent.rounds().len(),
        1,
        "the re-ingest spends no round of its own: {:?}",
        sent.rounds()
    );
}
