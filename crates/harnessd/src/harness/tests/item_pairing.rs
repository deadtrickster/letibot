//! Rows and the ids they were announced under. The event carries both, so the head's copy of a row
//! is the room's own pairing - and a round that needed more than one attempt still has one account.

use super::*;
use letibot_room::chat::Reach;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// A door that answers a script, one answer per call: a reply cut at its cap, then the rest of it.
struct Scripted {
    answers: Mutex<Vec<(String, letibot_backend::Finish)>>,
    /// A room line to push while the FIRST call is being answered: the one shape a test cannot set
    /// up from outside, since the round takes what arrived under it at the boundary it is at.
    inject: Mutex<Option<(String, String)>>,
}

impl Scripted {
    fn new(answers: Vec<(String, letibot_backend::Finish)>) -> Scripted {
        Scripted {
            answers: Mutex::new(answers),
            inject: Mutex::new(None),
        }
    }

    /// A room dm that lands in the round itself, as the two did in the arangodb round this test is
    /// for.
    fn while_it_runs(self, session: &str, line: &str) -> Scripted {
        *self.inject.lock().unwrap() = Some((session.to_string(), line.to_string()));
        self
    }
}

impl letibot_backend::MessagesBackend for Scripted {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "kimi"
    }
    fn model(&self) -> &str {
        "kimi-k2"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        if let Some((me, line)) = self.inject.lock().unwrap().take() {
            crate::room::wake::push_chat(&me, 7, Reach::Addressed, line);
        }
        let mut script = self.answers.lock().unwrap();
        assert!(
            !script.is_empty(),
            "the round asked the door more times than the script has answers"
        );
        let (text, finish) = script.remove(0);
        Ok(letibot_backend::Completion {
            text,
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 40,
                cached_tokens: 0,
                generated_tokens: 9,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A harness on a provider session: the byte vocabulary, so no GGUF is needed, and no head.
fn a_harness(id: &str) -> (Harness, std::path::PathBuf) {
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{id}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "kimi".into(),
        model: None,
        api_key: Some("sk-not-used".into()),
        thinking: false,
    });
    // The fixture's own file: with none named this session would follow the operator's, whose
    // path another test's `HOME` moves under it (#8055).
    cfg.providers_file = Some(fixture_providers(&dir));
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    (h, dir)
}

/// The body the head holds for every row it was told about, by the row's id: whichever event
/// carried it. A row whose announcement was too large to carry it arrives as its own content event.
fn bodies_on_the_head(hub: &Arc<Hub>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for e in hub.retained() {
        match &e.event {
            SessionEvent::TranscriptAppended {
                item_id,
                item: Some(item),
                ..
            } => {
                out.insert(item_id.clone(), letibot_sessionlog::view::body_of(item));
            }
            SessionEvent::TranscriptContent { item_id, item } => {
                out.insert(item_id.clone(), letibot_sessionlog::view::body_of(item));
            }
            _ => {}
        }
    }
    out
}

/// Every `record_item_pairing` warning the session's log carries: a developer's diagnostic, and the
/// one an operator saw as "the head may show empty rows".
fn pairing_warnings(hub: &Arc<Hub>) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } if code == "record_item_pairing" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect()
}

/// R515, from mac1 #4532 (arangodb, turn `t88#1235`, round 1244): a round whose reply was cut and
/// then asked for the rest of announced three rows - the room's dm, the cut answer, the rest - and
/// reported one, so the head was told about three rows it could pair only one of and drew the long
/// one empty. The pairing is the announcement's own: the id and the row arrive on the same event.
#[test]
fn a_round_that_was_cut_and_continued_hands_every_row_its_own_body() {
    let (mut h, dir) = a_harness("s-r515-cut-and-dm");
    let me = h.cfg.session_id.clone();
    // The answer is longer than a row that rides its own announcement, so the head can only draw it
    // from the pairing: this is the row the daemon left empty.
    let rest = "the rest of the answer, in one long breath ".repeat(256);
    h.provider = Some(Box::new(
        Scripted::new(vec![
            (
                "the first half, cut at the door's cap".into(),
                letibot_backend::Finish::Length,
            ),
            (rest.clone(), letibot_backend::Finish::Stop),
        ])
        // A room dm arriving under the first attempt: the round appends it as one of its own rows,
        // and the attempt that reports the round cannot name it.
        .while_it_runs(
            &me,
            "#7 [host] from s-b (session) to @you\n> the port is 8080",
        ),
    ));
    let reply = h.submit_operator("say it").expect("the turn runs");
    // The turn's text is every attempt's words in order: the cut half, then what the continuation
    // added.
    assert!(
        reply.text.ends_with(&rest),
        "the round continued where it stopped: {}",
        reply.text.chars().take(120).collect::<String>()
    );

    assert_eq!(
        pairing_warnings(&h.hub),
        Vec::<String>::new(),
        "a round that took two attempts was reported as a daemon bug"
    );
    assert!(
        h.session
            .items
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("the port is 8080")),
        "the dm did not land in the round at all, so nothing was tested: {:?}",
        h.session
            .items
            .iter()
            .map(letibot_sessionlog::view::body_of)
            .collect::<Vec<_>>()
    );
    let bodies = bodies_on_the_head(&h.hub);
    let transcript: Vec<String> = h
        .session
        .items
        .iter()
        .map(letibot_sessionlog::view::body_of)
        .collect();
    let missing: Vec<(usize, String)> = {
        let mut missing = Vec::new();
        for (i, body) in transcript.iter().enumerate() {
            let id = format!("{}.{}", h.session.transcript_id, i);
            if bodies.get(&id) != Some(body) {
                missing.push((i, body.chars().take(40).collect()));
            }
        }
        missing
    };
    assert!(
        missing.is_empty(),
        "the head cannot draw these rows with their own body: {missing:?}\n\
         it holds: {:?}",
        bodies.keys().collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The check the warning names still fires for what it names: a row the caller reports that no
/// event announced is a row the model has and the head was never told about. What a retried round
/// does - announce rows the last attempt's report cannot name - is not that.
#[test]
fn a_row_that_no_event_announced_is_still_a_daemon_bug() {
    let hub = Hub::new("s-r515-unannounced");
    let mut sink = CapturingSink::new(hub.clone());
    let told = user("the row the head was told about");
    sink.emit(TurnEvent::TranscriptAppended {
        item_id: "s-r515-unannounced.0".into(),
        kind: "user",
        ledger_head: "0".into(),
        tokens: 6,
        item: Box::new(told.clone()),
    });
    let unnamed = user("this row was appended and never announced");
    let rows = reconcile_rows(&hub, &mut sink, &[told, unnamed]);
    assert_eq!(
        rows.len(),
        1,
        "the pairing is the announcement's, not the caller's list"
    );
    let warnings = pairing_warnings(&hub);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("never announced"),
        "the warning does not name what happened: {}",
        warnings[0]
    );
}
