//! The auto title comes from the brief or first prompt a person or seat sent, never from a notice
//! the harness opened the turn with - a room digest, a `[meanwhile]` batch, a monitor row.

use super::*;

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
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Answers;

impl letibot_backend::MessagesBackend for Answers {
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
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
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

fn open(dir: &Scratch, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.store = Some(dir.0.join("sessions.db"));
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    h.provider = Some(Box::new(Answers));
    h
}

const DIGEST: &str = "#7605 [project/a156c9c34c8e] digest\n10 earlier room lines are held for you";

fn user_texts(h: &Harness) -> Vec<(letibot_transcript::Speaker, String)> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { speaker, parts } => parts.iter().find_map(|p| match p {
                UserPart::Text { text } => Some((speaker.clone(), text.clone())),
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

#[test]
fn a_notice_row_before_the_brief_does_not_name_the_session() {
    let dir = Scratch::new("title-notice");
    let sid = "s-title-notice";
    let mut h = open(&dir, sid);
    crate::room::wake::push_chat(sid, 7605, letibot_room::chat::Reach::Passing, DIGEST.into());

    h.submit_operator("Fix the auto title so a notice never names it")
        .expect("the turn runs");

    let rows = user_texts(&h);
    assert_eq!(
        rows[0].1, DIGEST,
        "the digest is the row that opened the turn"
    );
    assert_eq!(
        rows[1].0,
        letibot_transcript::Speaker::Operator,
        "the brief follows the notice"
    );
    assert_eq!(
        h.config().title,
        "fix-the-auto-title-so",
        "the session is named from the brief, not the digest"
    );
}

#[test]
fn a_seats_brief_names_the_session_ahead_of_a_notice_row() {
    let dir = Scratch::new("title-peer");
    let sid = "s-title-peer";
    let mut h = open(&dir, sid);
    crate::room::wake::push_chat(sid, 7605, letibot_room::chat::Reach::Passing, DIGEST.into());

    h.submit_voiced(
        &Voice::Peer("cc@letibot-d5d".into()),
        "Fix the auto title so a notice never names it",
        Vec::new(),
        Vec::new(),
    )
    .expect("the turn runs");

    let title = h.config().title.clone();
    assert_ne!(title, "7605-project-a156c9c34c8e-digest", "{title}");
    assert!(title.contains("fix-the-auto-title"), "{title}");
}
