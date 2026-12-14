//! What a round is SENT above the history is the session's PINNED prefix: the system bytes and the
//! tool list move only at a base rebuild - a re-seat or a compaction - so a note written off disk and
//! a deploy that changes a tool's text leave every round until then byte-identical (`R499`).
//!
//! The byte vocabulary throughout: a provider stub answers, so no GGUF and no server is needed, and
//! these tests cannot be skipped by a build without `local` (`vocab_gguf()` is `None` there, and a
//! fixture that returns early on it reports `ok` for a check that never ran).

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

/// What a round was sent ABOVE the history: the system bytes and the tool text, verbatim. This is
/// the bytes the server hashes for its prefix cache, which is what a drift costs a re-prefill of.
type Rounds = Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

#[derive(Clone, Default)]
struct Sent(Rounds);

impl Sent {
    fn rounds(&self) -> Vec<(String, Vec<String>)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
        self.0
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((req.system.to_string(), req.tools_json.to_vec()));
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

/// The review queue's own session id: a session no person answers, so a stale prompt has a decision
/// the harness takes rather than a card.
const QUEUE: &str = "s-gatekeeper-0123456789ab";

/// R542: the budget a fresh session's first request has, in bytes of the byte vocabulary (one
/// token per byte, which is what this file runs on). Measured on lab2x1 at 147,350 tokens before
/// the notes index was bounded - 92% of it one index - and 20,676 after; this fixture with 300
/// notes composes 39,657 bytes, and the budget leaves room for one tool's prose on top without
/// leaving room for a second helping of what was cut.
const FIRST_REQUEST_BYTES: usize = 48_000;

fn config(dir: &Scratch, id: &str) -> Config {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    cfg
}

fn parts(cfg: &Config) -> Parts {
    let parts = Parts::load(cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    parts
}

/// A session on `dir`'s store.
fn opened(dir: &Scratch, id: &str) -> (Harness, Arc<letibot_sessionlog::registry::Registry>) {
    opened_with(dir, id, |_| {})
}

/// [`opened`] with the config a different build (or a deploy) would hand it.
fn opened_with(
    dir: &Scratch,
    id: &str,
    tweak: impl FnOnce(&mut Config),
) -> (Harness, Arc<letibot_sessionlog::registry::Registry>) {
    let mut cfg = config(dir, id);
    tweak(&mut cfg);
    let parts = parts(&cfg);
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry.clone())
        .expect("the session opens");
    (h, registry)
}

/// One turn whose request is recorded: the session speaks whatever its prefix is, and the stub
/// answers so nothing waits on a server.
fn turn(h: &mut Harness, sent: &Sent, words: &str) {
    h.provider = Some(Box::new(Recorded(sent.clone())));
    h.submit_operator(words).expect("the turn runs");
}

fn notes_updates(h: &Harness) -> Vec<String> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::System {
                text,
                origin: SystemOrigin::Update,
            } if text.starts_with("Standing notes") => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A note written while the daemon was down is NOT in the prompt the resumed session speaks, and it
/// is not announced as a prompt change on its first turn: the notes index is refreshed where a
/// rebuild happens (a compaction, a re-seat), and until then message 0 is the bytes it was seated
/// with. The defect this pins: `cfg.system` was recomposed with the LIVE notes at every open, so a
/// session came back claiming a prompt it did not send, and said "the standing notes moved" about a
/// section the model had never been given.
#[test]
fn a_resumed_session_speaks_the_prompt_it_was_seated_with() {
    let dir = Scratch::new("pin-notes");
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();

    let sent = Sent::default();
    {
        let (mut h, _) = opened(&dir, QUEUE);
        assert!(
            h.config().system.contains("note-one"),
            "the fixture must carry the note it wrote at open"
        );
        turn(&mut h, &sent, "first");
    }
    let was = sent.rounds();
    assert_eq!(was.len(), 1, "one round on the first open");

    // The edit, while nothing holds the session.
    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();

    let (mut h, registry) = opened(&dir, QUEUE);
    assert!(h.resumed().is_some(), "the seeded session must resume");
    assert_eq!(
        h.config().system,
        h.prefix.system,
        "the prompt the harness CLAIMS is the one it sends: message 0 is frozen"
    );
    assert!(
        !h.config().system.contains("note-two"),
        "a note written while the session was down is folded in at the next rebuild, not at open"
    );
    assert_eq!(
        registry.stale_prefix(QUEUE),
        None,
        "a note is not a stale prefix"
    );

    turn(&mut h, &sent, "second");
    let now = sent.rounds();
    assert_eq!(now.len(), 2, "{now:?}");
    assert_eq!(
        now[0], now[1],
        "the round after the restart is sent the SAME system bytes and tool text"
    );
    assert_eq!(
        notes_updates(&h),
        Vec::<String>::new(),
        "nothing about the prompt moved, so nothing may say it did: {:?}",
        notes_updates(&h)
    );

    // And the rebuild is where it lands: a re-seat reads both off disk.
    h.reingest().expect("the re-seat must land");
    turn(&mut h, &sent, "third");
    let after = sent.rounds();
    let third = after.last().expect("a round after the re-seat");
    assert!(
        third.0.contains("note-two"),
        "a re-seat refreshes the notes index: {}",
        third.0
    );
    assert_ne!(third, &now[1], "and the prompt it speaks is a new one");
}

/// A deploy that changes what the tool list says - here a tool the session was seated with is no
/// longer composed - is not sent to a session that was seated before it: the pinned bytes stay, the
/// stale-prompt state is raised, and only a re-seat puts the new list on the wire.
#[test]
fn a_tool_a_deploy_removed_is_not_sent_until_a_reseat() {
    let dir = Scratch::new("pin-deploy");
    let id = "s-pinned-tools";
    let sent = Sent::default();
    let seated: Vec<String>;
    {
        let (mut h, _) = opened(&dir, id);
        assert!(
            h.wiring().seated.iter().any(|s| s == "flowy"),
            "the fixture must seat the tool the deploy removes: {:?}",
            h.wiring().seated
        );
        seated = h.prefix.tools_json.clone();
        turn(&mut h, &sent, "first");
    }
    let was = sent.rounds();
    assert_eq!(was.len(), 1);

    // The deploy: the same session, a build that seats this role without its write-class tools.
    let (mut h, registry) = opened_with(&dir, id, |cfg| {
        cfg.downgrade = letibot_tools::schema::Downgrade::parse("read-only").expect("a downgrade");
    });
    assert!(h.resumed().is_some(), "the seeded session must resume");
    let stale = registry
        .stale_prefix(id)
        .expect("a changed tool list is the stale-prompt state, and a head is told");
    assert!(
        stale.contains("flowy") && stale.contains("In the prompt but not seated here"),
        "it names what moved: {stale}"
    );
    assert!(
        !h.wiring().seated.iter().any(|s| s == "flowy"),
        "the fixture must really have lost the tool, or nothing changed: {:?}",
        h.wiring().seated
    );

    turn(&mut h, &sent, "second");
    let now = sent.rounds();
    assert_eq!(now.len(), 2);
    assert_eq!(
        now[1].1, seated,
        "the pinned tool list is still what the model is sent"
    );
    assert_eq!(now[1].0, now[0].0, "and the system bytes are unchanged");

    h.reingest().expect("the re-seat must land");
    turn(&mut h, &sent, "third");
    let third = sent.rounds().pop().expect("a round after the re-seat");
    assert!(
        !third.1.iter().any(|t| t.contains("\"name\": \"flowy\"")),
        "a re-seat is the one thing that sends the tools seated now"
    );
    assert_eq!(
        registry.stale_prefix(id),
        None,
        "and the session no longer speaks a stale prompt"
    );
}

/// The tool text a restarted daemon sends is the STORED row's, byte for byte: the record of what the
/// conversation was seated with, never what the new build would render. Staged here by rewriting
/// that row, which is the only place a deploy's older text can live - a session cannot be handed a
/// build it was not opened by.
#[test]
fn the_stored_tool_text_is_what_a_restarted_session_sends() {
    let dir = Scratch::new("pin-tools");
    let id = "s-pinned-stored";
    let sent = Sent::default();
    let old = "the read tool as it was when this session was seated";
    let prefix_id;
    {
        // A session a person answers and no server holds: its prompt moves only when they say so,
        // which is what makes the round after the restart the pinned one.
        let (mut h, _) = opened(&dir, id);
        assert!(
            h.prefix
                .tools_json
                .iter()
                .any(|t| t.contains("\"name\": \"read\"")),
            "the fixture must seat the tool it stages: {:?}",
            h.wiring().seated
        );
        prefix_id = h.prefix_id.clone();
        turn(&mut h, &sent, "first");
    }
    let was = sent.rounds();
    assert_eq!(was.len(), 1);

    let staged = serde_json::json!({
        "type": "function",
        "function": {
            "name": "read",
            "description": old,
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
        }
    })
    .to_string();
    let store = letibot_tokencore::store::Store::open(&dir.0.join("sessions.db"))
        .expect("the store the first open wrote");
    store
        .connection_of("stable_prefix")
        .execute(
            "UPDATE stable_prefix SET tools_json = ?2 WHERE id = ?1",
            letibot_tokencore::rusqlite::params![
                prefix_id,
                serde_json::to_string(&vec![staged.clone()]).unwrap(),
            ],
        )
        .expect("the deployed text staged in the record");
    drop(store);

    let (mut h, _) = opened(&dir, id);
    assert!(h.resumed().is_some(), "the seeded session must resume");
    turn(&mut h, &sent, "second");
    let now = sent.rounds();
    assert_eq!(now.len(), 2);
    assert_eq!(
        now[1].0, now[0].0,
        "the system bytes are the same as the round before the restart"
    );
    assert_eq!(
        now[1].1,
        vec![staged.clone()],
        "and the tool text is the STORED row's, not what this build composes"
    );

    h.reingest().expect("the re-seat must land");
    turn(&mut h, &sent, "third");
    let third = sent.rounds().pop().expect("a round after the re-seat");
    assert!(
        third.1.iter().any(|t| t.contains("\"name\": \"read\"")),
        "a re-seat is the one thing that sends the text seated now: {:?}",
        third.1.len()
    );
    assert_ne!(third.1, now[1].1, "and it is not the stored copy");
}

/// R542: the FIRST request of a fresh session has a budget, and the size of the notes directory
/// does not set it. Measured on lab2x1, 2026-12-15 (`docs/review/2026-12-15-first-turn-size.md`):
/// a fresh session sent 147,350 tokens of which 134,926 (92%) were the index of 314 project
/// notes, and the operator's Mac session sent 114,000 the same way. Three hundred notes here -
/// more than this repository holds - and every tool seated: the prefix (system + tool schemas) is
/// in bytes, since this file runs on the byte vocabulary, and the budget is the one number a
/// change that adds a tool's prose or a second copy of a note has to stay under.
#[test]
fn a_fresh_sessions_first_request_is_bounded_whatever_the_notes_directory_holds() {
    let dir = Scratch::new("first-request-budget");
    std::fs::write(
        dir.0.join("AGENTS.md"),
        "# Rules\n\nBuild with `cargo test -p`, never `--workspace`.\n",
    )
    .unwrap();
    let mut cfg = config(&dir, "s-first-request-budget");
    cfg.notes_home = Some(dir.0.join("notes"));
    let notes = cfg.project_notes();
    assert!(
        !notes.as_os_str().is_empty(),
        "the fixture names a notes checkout"
    );
    std::fs::create_dir_all(&notes).unwrap();
    for i in 0..300 {
        std::fs::write(
            notes.join(format!("note-{i:03}.md")),
            format!(
                "<!-- abstract: note {i} is about item {i} -->\n\n# Note {i}\n\n\
                 The first sentence about item {i}, long enough that a lead is a lead and not a \
                 heading. A second sentence.\n\n## Detail {i}\n\nProse that stays out of the \
                 prompt unless the note is fetched.\n"
            ),
        )
        .unwrap();
    }
    let parts = parts(&cfg);
    let hub = Hub::new("s-first-request-budget");
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let sent = Sent::default();
    turn(&mut h, &sent, "exit");
    let rounds = sent.rounds();
    let (system, tools) = rounds.first().expect("the turn sent one request");
    let prefix = system.len() + tools.iter().map(|t| t.len()).sum::<usize>();

    assert!(
        system.contains("older note(s) are not indexed here"),
        "a notes index that ran out of budget says so, or the model reads a partial list as the \
         whole corpus: {} bytes of system",
        system.len()
    );
    assert!(
        system.matches("\n### ").count() < 60,
        "three hundred notes do not all reach the prompt: {} entries",
        system.matches("\n### ").count()
    );
    assert!(
        prefix <= FIRST_REQUEST_BYTES,
        "a fresh session's first request is {prefix} bytes ({} system + {} tools), over its \
         {FIRST_REQUEST_BYTES}-byte budget: a note the prompt cannot hold belongs behind \
         `notes list`/`notes search`, not in message 0",
        system.len(),
        tools.iter().map(|t| t.len()).sum::<usize>(),
    );
}
