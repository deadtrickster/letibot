//! A wake carrying only passing-by room talk runs cheap (thinking off, a small cap) and
//! may end in silence, which is never nudged. Anything addressed makes it a full turn.

use super::super::turns::CHEAP_WAKE_TOKENS;
use super::*;
use letibot_room::chat::Reach;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// What each request asked for: its `thinking` flag and its token cap.
type Asked = Vec<(Option<bool>, Option<u32>)>;

/// What each request asked for, and what the fake answers: `Finish::Length` with only
/// reasoning is the round a nudge would answer on a full turn.
struct Recorder {
    seen: Arc<Mutex<Asked>>,
    finish: letibot_backend::Finish,
    text: &'static str,
    reasoning: &'static str,
    reshapes: bool,
}

impl letibot_backend::MessagesBackend for Recorder {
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
    fn thinking_off_reshapes_the_prompt(&self) -> bool {
        self.reshapes
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.seen
            .lock()
            .unwrap()
            .push((req.thinking, req.max_output_tokens));
        Ok(letibot_backend::Completion {
            text: self.text.into(),
            reasoning: self.reasoning.into(),
            tool_calls: Vec::new(),
            finish: self.finish.clone(),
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

type Seen = Arc<Mutex<Vec<(Option<bool>, Option<u32>)>>>;

fn a_harness(
    id: &str,
    finish: letibot_backend::Finish,
    reasoning: &'static str,
) -> Option<(Harness, Seen, std::path::PathBuf)> {
    a_harness_on(id, finish, "", reasoning, false)
}

/// A door that answers in words, for a test that counts requests: a full turn asks an empty answer
/// again.
fn a_harness_that_answers(id: &str) -> Option<(Harness, Seen, std::path::PathBuf)> {
    a_harness_on(id, letibot_backend::Finish::Stop, "noted", "", false)
}

fn a_harness_on(
    id: &str,
    finish: letibot_backend::Finish,
    text: &'static str,
    reasoning: &'static str,
    reshapes: bool,
) -> Option<(Harness, Seen, std::path::PathBuf)> {
    let gguf = crate::vocab_gguf()?;
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{id}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = Some(gguf);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let mut h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    let seen: Seen = Arc::default();
    h.provider = Some(Box::new(Recorder {
        seen: seen.clone(),
        finish,
        text,
        reasoning,
        reshapes,
    }));
    Some((h, seen, dir))
}

/// A door that refuses until it is owed nothing, then answers - the shape `/retry` meets. Like
/// [`Recorder`], it records what every request asked for.
struct RefusesThenAnswers {
    seen: Seen,
    owed: Arc<AtomicUsize>,
}

impl letibot_backend::MessagesBackend for RefusesThenAnswers {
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
        self.seen
            .lock()
            .unwrap()
            .push((req.thinking, req.max_output_tokens));
        let owed = self.owed.load(Ordering::SeqCst);
        if owed > 0 {
            self.owed.store(owed - 1, Ordering::SeqCst);
            return Err(letibot_backend::BackendError::Refused {
                status: 503,
                body: r#"{"error":{"message":"the door is having a bad minute"}}"#.into(),
                retry_after: None,
            });
        }
        Ok(letibot_backend::Completion {
            text: "the answer, in full".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 40,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A session whose door refuses the first call and answers every one after.
fn a_door_that_refuses_once(id: &str) -> Option<(Harness, Seen, std::path::PathBuf)> {
    let gguf = crate::vocab_gguf()?;
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{id}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = Some(gguf);
    // The refusal has to end the turn: a session that retries would ask again and be answered.
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let mut h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    let seen: Seen = Arc::default();
    h.provider = Some(Box::new(RefusesThenAnswers {
        seen: seen.clone(),
        owed: Arc::new(AtomicUsize::new(1)),
    }));
    Some((h, seen, dir))
}

/// The 512 belongs to the cheap wake and to nothing else. A kept request carries the SHAPE the
/// round was sent in; the cap is the next round's own budget. A `/retry` of a dead cheap wake
/// therefore answers a person's prompt with a main round's cap, not with 512.
#[test]
fn a_retry_of_a_failed_cheap_round_does_not_carry_the_cheap_cap() {
    let Some((mut h, seen, dir)) = a_door_that_refuses_once("s-r169-retried") else {
        return;
    };
    let me = h.cfg.session_id.clone();
    crate::room::wake::push_chat(
        &me,
        0,
        Reach::Passing,
        "#7 [host] from s-b (session) to all, passing by\n> fyi".into(),
    );
    let _ = h.wake();
    let cheap = {
        let caps = seen.lock().unwrap();
        caps.first()
            .copied()
            .expect("the cheap wake sent a request")
    };
    assert_eq!(
        cheap.1,
        Some(CHEAP_WAKE_TOKENS),
        "the cheap wake did not run under its own cap: {cheap:?}"
    );
    assert!(
        h.has_failed_turn(),
        "the failed round kept nothing, so `/retry` had nothing to ask again"
    );
    assert!(!h.cheap_turn, "the flag does not outlive the failed turn");

    h.retry_failed_turn().expect("the retry answers");
    let caps = seen.lock().unwrap();
    let last = caps.last().copied().expect("the retry sent a request");
    assert_ne!(
        last.1,
        Some(CHEAP_WAKE_TOKENS),
        "`/retry` ran a main turn under the cheap wake's cap: {caps:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn nudged(h: &Harness) -> bool {
    h.session.items.iter().any(|i| {
        letibot_sessionlog::view::body_of(i).contains("Make the tool call or give the answer now")
    })
}

/// A passing-by note wakes a cheap turn: thinking off and the cap on its request, and an empty
/// answer is the end of it. An addressed note wakes a full one.
#[test]
fn a_passing_by_wake_runs_with_thinking_off_and_the_cap() {
    let Some((mut h, seen, dir)) = a_harness("s-r169-cheap", letibot_backend::Finish::Stop, "")
    else {
        return;
    };
    let me = h.cfg.session_id.clone();
    crate::room::wake::push_chat(
        &me,
        0,
        Reach::Passing,
        "#3 [host] from s-b (session) to all, passing by\n> build is red".into(),
    );
    let reply = h.wake().expect("the wake runs").expect("a turn ran");
    assert_eq!(reply.text, "", "silence is the expected end");
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[(Some(false), Some(CHEAP_WAKE_TOKENS))],
        "one cheap round"
    );
    assert!(!h.cheap_turn, "the flag does not outlive the turn");
    assert_eq!(h.engine.thinking, None);

    crate::room::wake::push_chat(
        &me,
        0,
        Reach::Addressed,
        "#4 [host] from s-b (session) to @you\n> port?".into(),
    );
    let _ = h.wake().expect("the wake runs");
    assert_eq!(
        seen.lock().unwrap().last().copied(),
        Some((None, None)),
        "an addressed note is a full turn"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cheap turn that spends its cap on reasoning ends silently: on a full turn the same round
/// is answered with a nudge and another round.
#[test]
fn a_silent_end_after_a_cheap_wake_is_not_nudged() {
    let Some((mut h, seen, dir)) = a_harness(
        "s-r169-silent",
        letibot_backend::Finish::Length,
        "this is not for me, so",
    ) else {
        return;
    };
    let me = h.cfg.session_id.clone();
    crate::room::wake::push_chat(
        &me,
        0,
        Reach::Passing,
        "#5 [host] from s-b (session) to all, passing by\n> fyi".into(),
    );
    let reply = h
        .wake()
        .expect("a silent end is not an error")
        .expect("a turn ran");
    assert_eq!(reply.text, "");
    assert_eq!(seen.lock().unwrap().len(), 1, "no second round");
    assert!(!nudged(&h), "a cheap turn's silence was nudged");
    let _ = std::fs::remove_dir_all(&dir);
}

/// On a door whose template renders the thinking switch, a passing-by wake is a full turn: a
/// cheap one would change the prompt's head and cost the next turn a whole prefill.
#[test]
fn a_passing_by_wake_keeps_the_prompt_on_a_door_whose_template_reads_the_switch() {
    let Some((mut h, seen, dir)) = a_harness_on(
        "s-r169-reshapes",
        letibot_backend::Finish::Stop,
        "",
        "",
        true,
    ) else {
        return;
    };
    let me = h.cfg.session_id.clone();
    crate::room::wake::push_chat(
        &me,
        0,
        Reach::Passing,
        "#3 [host] from s-b (session) to all, passing by\n> build is red".into(),
    );
    let _ = h.wake().expect("the wake runs");
    assert_eq!(
        seen.lock().unwrap().first().copied(),
        Some((None, None)),
        "the conversation's own thinking and no cap"
    );
    assert!(!h.cheap_turn);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A held note is never a turn of its own. The room pushed a line nothing rang for - a peer's
/// introduction, a post naming nobody that touches none of the seat's work - and the next bell
/// (the room rings one every few seconds on a busy box) opened a turn that carried it alone. On a
/// 425k session that was a full prompt per note, answered "Nothing pending." MEASURED 2026-12-25:
/// five such turns in a day on one session, 2.1M prompt tokens. The wake now hands the notes back
/// unacked, sends no request, rings nothing, and the next turn owed for a reason of its own says
/// them under the one heading.
#[test]
fn a_wake_whose_whole_take_is_held_notes_runs_no_turn() {
    let Some((mut h, seen, dir)) = a_harness_that_answers("s-r8188-notes") else {
        return;
    };
    let me = h.cfg.session_id.clone();
    for (seq, said) in [
        (
            7611u64,
            "#7611 [project/42ce9f1aae08] from mac-build-with-claude-de@mac1 (external) to all, passing by",
        ),
        (
            7612,
            "#7612 [project/42ce9f1aae08] from s-peer (session) to all, passing by",
        ),
    ] {
        crate::room::wake::push_chat_in(
            &me,
            "project/42ce9f1aae08",
            seq,
            Reach::Passing,
            format!("{said}\n> nothing asked"),
            true,
        );
    }
    // Bell after bell: every wake finds the notes and none of them is a turn.
    for _ in 0..3 {
        assert!(
            h.wake().expect("the wake runs").is_none(),
            "a held note opened a turn"
        );
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "a wake with nothing actionable sent a request: {:?}",
        seen.lock().unwrap()
    );
    assert_eq!(
        crate::room::wake::waiting(&me),
        2,
        "the notes are still owed, unacked, in the order they arrived"
    );
    assert_eq!(
        crate::room::wake::said_upto(&me),
        0,
        "and nothing was marked said"
    );
    assert!(
        h.session
            .items
            .iter()
            .all(|i| !letibot_sessionlog::view::body_of(i).contains("#7611")),
        "no row was written for a note"
    );

    // A line that rings - a dm - opens the turn, and the notes ride it under one heading.
    crate::room::wake::push_chat_in(
        &me,
        "dm",
        7613,
        Reach::Dm,
        "#7613 [dm] from s-peer (session) to dm\n> port?".into(),
        false,
    );
    h.wake()
        .expect("the wake runs")
        .expect("the dm opened a turn");
    assert_eq!(seen.lock().unwrap().len(), 1, "one turn, for the dm");
    let said: Vec<String> = h
        .session
        .items
        .iter()
        .map(letibot_sessionlog::view::body_of)
        .collect();
    let row = said
        .iter()
        .rev()
        .find(|t| t.contains("#7613"))
        .expect("the turn's row");
    assert!(
        row.starts_with("[meanwhile] 2 room messages while you were idle:"),
        "{row}"
    );
    let first = row.find("#7611").expect("the first note");
    let second = row.find("#7612").expect("the second note");
    let dm = row.find("#7613").expect("the dm");
    assert!(first < second && second < dm, "not in arrival order: {row}");
    assert_eq!(crate::room::wake::waiting(&me), 0, "one take said them all");
    assert_eq!(
        crate::room::wake::said_upto(&me),
        7613,
        "the turn that carried them acked through them"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Held notes and a cause of the wake's own: the cause opens the turn and the note rides it.
#[test]
fn a_held_note_rides_the_turn_something_else_opens() {
    let Some((mut h, seen, dir)) = a_harness_that_answers("s-r8188-rides") else {
        return;
    };
    let me = h.cfg.session_id.clone();
    crate::room::wake::push_chat_in(
        &me,
        "host",
        7621,
        Reach::Passing,
        "#7621 [host] from s-b (session) to all, passing by\n> fyi".into(),
        true,
    );
    h.board_notices.push("the board moved".into());
    h.wake()
        .expect("the wake runs")
        .expect("the board's news opened a turn");
    assert_eq!(seen.lock().unwrap().len(), 1, "one turn for both");
    let said: String = h
        .session
        .items
        .iter()
        .map(letibot_sessionlog::view::body_of)
        .collect();
    assert!(
        said.contains("the board moved") && said.contains("#7621"),
        "{said}"
    );
    assert_eq!(crate::room::wake::waiting(&me), 0, "the note was said");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One message is read once, whatever pushes it again. The room's delivery is at least once: a
/// coordinator restart re-pushed a line the session had already read, and the next bell read it
/// again as a turn. The ack a door writes is the mark; a push at or below it is dropped at the pen.
#[test]
fn a_room_line_a_turn_already_carried_is_not_a_turn_again() {
    let Some((mut h, seen, dir)) = a_harness_that_answers("s-r8188-said") else {
        return;
    };
    let me = h.cfg.session_id.clone();
    crate::room::wake::push_chat_in(
        &me,
        "project/42ce9f1aae08",
        7611,
        Reach::Dm,
        "#7611 [dm] from s-peer (session) to dm\n> the one thing that is yours".into(),
        false,
    );
    h.wake()
        .expect("the wake runs")
        .expect("the dm opened a turn");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(crate::room::wake::said_upto(&me), 7611);

    // The coordinator restarted and pushed the same line again: said once, and not a turn.
    crate::room::wake::push_chat_in(
        &me,
        "project/42ce9f1aae08",
        7611,
        Reach::Dm,
        "#7611 [dm] from s-peer (session) to dm\n> the one thing that is yours".into(),
        false,
    );
    assert_eq!(crate::room::wake::waiting(&me), 0, "dropped at the push");
    assert!(
        h.wake().expect("the wake runs").is_none(),
        "a line already read opened a turn"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "no second request for one message"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
