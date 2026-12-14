//! Which of the box's server queues a turn's requests join: only a person's own typing is somebody
//! waiting, and a seat's line is not, however the socket spells it.
//!
//! The assertions read `Harness::waiting`, the closure the door installs on its provider and takes
//! at every request (`harness/models.rs`), so what they check is the class the next round goes out
//! with - not a flag that could drift from it.

use super::*;
use letibot_provider::priority::Priority;
use letibot_sessionlog::{CommandKind, PromptDelivery, protocol::Caps};

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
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

/// A model that answers at once: the class a request claims is the question here, not the answer.
struct Answers;

impl letibot_backend::MessagesBackend for Answers {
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
        false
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

/// A session on `dir`'s store with nobody attached and nothing to wait for.
fn open(dir: &Scratch, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    h.provider = Some(Box::new(Answers));
    h
}

/// The voice of a prompt a head of `kind` sent, as the daemon reads it off the queue: the socket
/// names no sender, which is the operator's own line until the head's kind says otherwise.
///
/// The head is handed back, so a test can take it away before the turn opens - a queue-lane
/// prompt outliving the connection that sent it.
fn a_prompts_voice(h: &Harness, kind: &str) -> (String, Voice) {
    let head = h.hub.attach(kind, "whoever", Caps::default(), 0).head_id;
    h.hub.submit(
        &head,
        "req-1",
        0,
        CommandKind::Prompt {
            text: "go".into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: PromptDelivery::Steer,
        },
    );
    let cmd = h.hub.try_command().expect("the prompt waits on the queue");
    (head, Voice::of_command(&cmd, Some(&h.hub)))
}

/// A bridged seat's line is an agent's. The socket hands a bridged connection the operator's own
/// signature, so the head's KIND is the only fact that tells them apart - and once the connection
/// is gone nothing is waiting on the answer.
#[test]
fn a_seat_that_opens_a_turn_leaves_it_batch() {
    let dir = Scratch::new("waiting-seat");
    let mut h = open(&dir, "s-waiting-seat");
    let (head, voice) = a_prompts_voice(&h, "remote");
    assert_eq!(
        voice,
        Voice::Operator(Some("remote".into())),
        "the fixture's premise: the socket reads a seat's connection as the operator's"
    );
    h.hub.detach(&head);
    h.submit_with_context_from("go", &[], None, &voice, Vec::new())
        .expect("the turn runs");
    assert_eq!(
        h.waiting().read(),
        Priority::Batch,
        "a seat's line is nobody's wait"
    );
}

/// The person typed it at their terminal, or in an editor's agent, and closed that head before the
/// answer came: the turn is still theirs, so the rounds after it are interactive with no head
/// attached. A fresh session per kind and ONE comparison, so neither kind can pass on the other's
/// flag and a failure names both.
#[test]
fn a_line_typed_in_a_persons_head_is_interactive_without_it() {
    let mut readings = Vec::new();
    for (tag, kind) in [("waiting-tui", "tui"), ("waiting-acp", "acp")] {
        let dir = Scratch::new(tag);
        let mut h = open(&dir, "s-waiting-person");
        let (head, voice) = a_prompts_voice(&h, kind);
        h.hub.detach(&head);
        h.submit_with_context_from("go", &[], None, &voice, Vec::new())
            .expect("the turn runs");
        readings.push((kind, h.waiting().read()));
    }
    assert_eq!(
        readings,
        vec![
            ("tui", Priority::Interactive),
            ("acp", Priority::Interactive)
        ],
        "a line typed in a person's own head is a person waiting"
    );
}

/// A `!` line's act is the DOOR's, not the socket's. Every head is handed the operator's signature,
/// so who typed the line has to come from the head's kind: a `job_kill` run from a person's own head
/// records a person (and a person's stop is FINAL), and every other kind says nobody rather than
/// recording a person who never typed. The browser bridge is the one that looks a person's and is
/// not - it carries a person's question and decides nothing.
#[test]
fn the_operator_doors_actor_follows_the_head_that_typed_it() {
    use letibot_tools::Actor;
    let dir = Scratch::new("waiting-actor");
    let h = open(&dir, "s-waiting-actor");
    let cases = [
        ("tui", "dead@lab2x1", Actor::Person),
        ("acp", "zed", Actor::Person),
        ("remote", "a-seat", Actor::Unsaid),
        ("editor", "an-editor", Actor::Unsaid),
        (
            "remote",
            letibot_sessionlog::BROWSER_IDENTITY,
            Actor::Unsaid,
        ),
        ("remote", letibot_sessionlog::MCP_IDENTITY, Actor::Unsaid),
    ];
    let mut read = Vec::new();
    for (kind, identity, _) in cases {
        let head = h.hub.attach(kind, identity, Caps::default(), 0).head_id;
        h.hub.submit(
            &head,
            "req-1",
            0,
            CommandKind::OperatorShell {
                line: "! ls".into(),
                who: identity.into(),
            },
        );
        let cmd = h.hub.try_command().expect("the line waits on the queue");
        read.push((
            kind,
            identity,
            Voice::of_command(&cmd, Some(&h.hub)).operator_actor(),
        ));
    }
    // One comparison, so a failure names every row rather than the first that differs.
    assert_eq!(
        read, cases,
        "a person's own heads are their hands, and every program's head says nobody"
    );
}

/// Nobody waits on a seat's turn until somebody arrives: a person attaching a head mid-turn makes
/// the very next request interactive.
#[test]
fn a_head_attaching_during_a_seat_turn_makes_the_next_request_interactive() {
    let dir = Scratch::new("waiting-arrives");
    let mut h = open(&dir, "s-waiting-arrives");
    let (head, voice) = a_prompts_voice(&h, "remote");
    h.hub.detach(&head);
    h.submit_with_context_from("go", &[], None, &voice, Vec::new())
        .expect("the turn runs");
    assert_eq!(
        h.waiting().read(),
        Priority::Batch,
        "the premise: the seat's head went with the turn it opened"
    );
    let _mine = h.hub.attach("tui", "dead", Caps::default(), 0);
    assert_eq!(
        h.waiting().read(),
        Priority::Interactive,
        "a person arrived while the turn was running"
    );
}
