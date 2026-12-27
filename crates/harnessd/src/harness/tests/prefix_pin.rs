//! What a round is SENT above the history is the session's PINNED prefix: the system bytes and the
//! tool list move only at a base rebuild - a re-seat or a compaction - so a note written off disk and
//! a deploy that changes a tool's text leave every round until then byte-identical.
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

/// The FIRST request of a fresh session is the build's fixed head plus a bounded late tier,
/// and the size of the notes directory does not set it. Three hundred notes here and the fixed
/// head: the late tier is bounded, so the first request stays at the head plus that budget.
const LATE_TIER_BYTES: usize = 16_000;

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

/// The fixed head: the build's one system text and the tool names of `head::schemas` plus the
/// flowy door. Fixtures assert against this.
fn assert_the_fixed_head(prefix: &StablePrefix) {
    assert_eq!(
        prefix.system,
        crate::config::head_system(),
        "the head system is the build's one fixed prompt"
    );
    let names: std::collections::BTreeSet<String> =
        crate::harness::open::tool_schemas(&prefix.tools_json)
            .into_keys()
            .collect();
    let mut want: std::collections::BTreeSet<String> =
        letibot_tools::head::names().iter().cloned().collect();
    want.insert("flowy".into());
    assert_eq!(
        names, want,
        "the head tools are the build's fixed head::schemas set plus flowy"
    );
}

/// Rewrite the stored stable_prefix rows' tools_json as an earlier build would have written them,
/// and clear the session's cached fingerprint so the reopen judges the stored bytes themselves.
fn stage_stored_tools(dir: &Scratch, id: &str, mut edit: impl FnMut(&mut Vec<String>)) {
    let store =
        letibot_tokencore::store::Store::open(&dir.0.join("sessions.db")).expect("the store");
    {
        let conn = store.connection_of("stable_prefix");
        let rows: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare("SELECT id, tools_json FROM stable_prefix")
                .expect("stable_prefix rows");
            let got = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .expect("query stable_prefix");
            got.map(|r| r.expect("a stable_prefix row")).collect()
        };
        for (pid, json) in rows {
            let mut tools: Vec<String> =
                serde_json::from_str(&json).expect("the stored tools_json parses");
            edit(&mut tools);
            conn.execute(
                "UPDATE stable_prefix SET tools_json = ?2 WHERE id = ?1",
                letibot_tokencore::rusqlite::params![
                    pid,
                    serde_json::to_string(&tools).expect("tools_json serialises")
                ],
            )
            .expect("the stored tools updated");
        }
    }
    store
        .connection_of("session")
        .execute(
            "UPDATE session SET prefix_fingerprint = NULL WHERE id = ?1",
            letibot_tokencore::rusqlite::params![id],
        )
        .expect("the cached fingerprint cleared");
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

/// A note written while the daemon was down does not move the late tier at the next open: the
/// resumed request shares the previous one's bytes through the history. The next fold re-reads the
/// notes, and what the fold seated is what a later restart speaks.
#[test]
fn a_resumed_session_speaks_the_late_tier_it_was_seated_with() {
    let dir = Scratch::new("pin-late");
    let note = |text: &str| std::fs::write(dir.0.join("AGENTS.md"), text).unwrap();
    note("note-one: the first generation\n");
    let sent = Sent::default();
    {
        let (mut h, _) = opened(&dir, QUEUE);
        assert!(
            h.late_system().contains("note-one"),
            "the fixture must carry the note it wrote in its late tier"
        );
        turn(&mut h, &sent, "first");
    }
    // The edit, while nothing holds the session.
    note("note-two: a later generation\n");

    let (mut h, registry) = opened(&dir, QUEUE);
    assert!(h.resumed().is_some(), "the seeded session must resume");
    assert_eq!(h.config().system, crate::config::head_system());
    assert_eq!(h.config().system, h.prefix.system);
    assert_eq!(
        registry.stale_prefix(QUEUE),
        None,
        "a note is not a stale prefix: the head and tools did not move"
    );
    turn(&mut h, &sent, "second");
    let now = sent.rounds();
    assert_eq!(now.len(), 2, "{now:?}");
    assert_eq!(now[0].1, now[1].1, "the tool text is unchanged");
    let (head0, late0) = letibot_transcript::split_late_system(&now[0].0);
    let (head1, late1) = letibot_transcript::split_late_system(&now[1].0);
    assert_eq!(head0, head1, "the head bytes are the same on both rounds");
    assert_eq!(
        late1, late0,
        "a restart rewrote the first user turn: the whole history goes cold"
    );
    assert_eq!(
        h.config().system_late,
        h.late_system(),
        "the config claims the tier the session speaks"
    );
    assert_eq!(notes_updates(&h), Vec::<String>::new());
    assert!(
        h.reseat_target().expect("probing").is_none(),
        "a note is not a reason to re-seat"
    );

    h.compact().expect("the fold lands");
    assert!(
        h.late_system().contains("note-two") && !h.late_system().contains("note-one"),
        "the fold re-reads the notes: {}",
        h.late_system()
    );
    let folded = h.late_system().to_string();
    drop(h);
    note("note-three: written after the fold\n");
    let (h, _) = opened(&dir, QUEUE);
    assert_eq!(h.late_system(), folded, "a fold moves the pin");
}

/// The line that announces a fold names the reserve the decision used. The round's reserve is the
/// rows in hand plus what the door may generate, twice the turn's headroom on our own server, so
/// naming the headroom reads as a fold that had room left.
#[test]
fn the_compacting_line_names_the_rounds_reserve() {
    let dir = Scratch::new("wall-line");
    let (mut h, _) = opened_with(&dir, "s-wall-line", |cfg| cfg.auto_compact = true);
    turn(&mut h, &Sent::default(), "first");
    // The round's count as a token vocabulary would report it: one for one with the ledger.
    let anchor = h.wall_anchor.as_mut().expect("the round measured");
    anchor.provider = anchor.ledger;
    anchor.scale = Some((1, 1));
    let resident = h.measure_resident().tokens;
    // Nine tenths full: over the round's eighth, under the turn's sixteenth.
    let window = resident * 10 / 9;
    h.cfg.context_window = Some(window);
    let pending = h.pending_since_the_last_round();
    assert!(pending > 0, "the reply is in hand");
    let reserve = h.cfg.shown_tokens(h.cfg.round_reserve(pending));
    let headroom = h.cfg.shown_wall().1;
    assert!(resident + headroom < window, "the turn's headroom fits");
    assert!(reserve > headroom);

    assert!(h.compact_if_at_the_wall(), "the round's reserve folds");
    let said = h
        .hub
        .retained()
        .iter()
        .find_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } if code == "compacting" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .expect("the fold is announced");
    assert!(
        said.contains(&format!("leaving less than the {reserve} ")),
        "{resident} of {window}, reserve {reserve}, headroom {headroom}: {said}"
    );
}

/// A deploy that changes the fixed head tool list - here an earlier build seated a tool this one
/// no longer has - is not sent to a session that was seated before it: the pinned bytes stay, the
/// stale-prompt state is raised, and only a re-seat puts the new list on the wire.
#[test]
fn a_tool_a_deploy_removed_is_not_sent_until_a_reseat() {
    let dir = Scratch::new("pin-deploy");
    let id = "s-pinned-tools";
    let sent = Sent::default();
    let with_head =
        |cfg: &mut Config| cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    {
        let (mut h, _) = opened_with(&dir, id, with_head);
        assert_the_fixed_head(&h.prefix);
        turn(&mut h, &sent, "first");
    }
    let was = sent.rounds();
    assert_eq!(was.len(), 1);

    // The deploy: an old build's head carried a tool this build's `head::schemas` no longer names.
    let retired = serde_json::json!({
        "type": "function",
        "function": {
            "name": "retired_by_deploy",
            "description": "a tool an earlier build seated",
            "parameters": {"type": "object"}
        }
    })
    .to_string();
    stage_stored_tools(&dir, id, |tools| tools.push(retired.clone()));
    let (mut h, registry) = opened_with(&dir, id, with_head);
    assert!(h.resumed().is_some(), "the seeded session must resume");
    assert_eq!(
        h.prefix.system,
        crate::config::head_system(),
        "the resumed head system is the build's fixed head"
    );
    assert!(
        crate::harness::open::tool_schemas(&h.prefix.tools_json).contains_key("retired_by_deploy"),
        "the resumed session keeps the stored old prefix bytes: {:?}",
        h.prefix.tools_json.len()
    );
    let pinned = h.prefix.tools_json.clone();
    let stale = registry
        .stale_prefix(id)
        .expect("a changed tool list is the stale-prompt state, and a head is told");
    assert!(
        stale.contains("retired_by_deploy") && stale.contains("In the prompt but not seated here"),
        "it names what moved: {stale}"
    );

    turn(&mut h, &sent, "second");
    let now = sent.rounds();
    assert_eq!(now.len(), 2);
    assert_eq!(
        now[1].1, pinned,
        "the pinned tool list is still what the model is sent"
    );
    assert_eq!(now[1].0, now[0].0, "and the system bytes are unchanged");

    h.reingest().expect("the re-seat must land");
    turn(&mut h, &sent, "third");
    let third = sent.rounds().pop().expect("a round after the re-seat");
    assert!(
        !crate::harness::open::tool_schemas(&third.1).contains_key("retired_by_deploy"),
        "a re-seat is the one thing that sends the tools seated now"
    );
    assert_eq!(
        crate::harness::open::tool_schemas(&third.1)
            .into_keys()
            .collect::<std::collections::BTreeSet<_>>(),
        letibot_tools::head::names()
            .iter()
            .cloned()
            .chain(std::iter::once("flowy".to_string()))
            .collect::<std::collections::BTreeSet<_>>(),
        "the re-seat lands on the current build's fixed head tools"
    );
    assert_eq!(
        registry.stale_prefix(id),
        None,
        "and the session no longer speaks a stale prompt"
    );
}

/// The late tier's tool-policy block is the one the session was SEATED with until a
/// re-seat. A box that comes up with another threshold in force - as a deploy that changes the
/// wording does - still gets the seated sentence on the resumed session's rounds, and only the
/// re-seat composes the new one.
#[test]
fn a_resumed_session_keeps_the_tool_policy_it_was_seated_with() {
    let dir = Scratch::new("pin-tool-policy");
    let id = "s-pinned-tool-policy";
    let sent = Sent::default();
    let with_head = |cfg: &mut Config, seconds: u64| {
        cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
        cfg.leticode_user.exec.foreground_seconds = Some(seconds);
    };
    {
        let (mut h, _) = opened_with(&dir, id, |cfg| with_head(cfg, 60));
        assert!(
            h.late_system()
                .contains("at 60s it is moved to the background"),
            "the fixture must seat the policy it asserts: {}",
            h.late_system()
        );
        turn(&mut h, &sent, "first");
    }
    // The deploy: an old build's head carried a tool this build's `head::schemas` no longer names,
    // so the resume has a prompt to re-seat onto; and the box now seats another threshold.
    let retired = serde_json::json!({
        "type": "function",
        "function": {
            "name": "retired_by_deploy",
            "description": "a tool an earlier build seated",
            "parameters": {"type": "object"}
        }
    })
    .to_string();
    stage_stored_tools(&dir, id, |tools| tools.push(retired.clone()));
    let (mut h, _) = opened_with(&dir, id, |cfg| with_head(cfg, 30));
    assert!(h.resumed().is_some(), "the seeded session must resume");
    assert!(
        h.late_system()
            .contains("at 60s it is moved to the background"),
        "the resumed session speaks the policy it was seated with: {}",
        h.late_system()
    );
    turn(&mut h, &sent, "second");
    let now = sent.rounds();
    assert_eq!(now.len(), 2, "{now:?}");
    assert_eq!(
        now[1].0, now[0].0,
        "the system bytes are unchanged until a re-seat"
    );
    h.reingest().expect("the re-seat must land");
    turn(&mut h, &sent, "third");
    let third = sent.rounds().pop().expect("a round after the re-seat");
    assert!(
        third.0.contains("at 30s it is moved to the background"),
        "the re-seat composes and pins this build's policy: {}",
        third.0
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

/// The FIRST request of a fresh session has a budget, and the size of the notes directory
/// does not set it. Three hundred notes here and every tool seated: the prefix (system + tool
/// schemas) is in bytes on the byte vocabulary, and the budget is the number a change adding a
/// tool's prose or a second copy of a note has to stay under.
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
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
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
    assert_the_fixed_head(&h.prefix);
    let head_bytes =
        h.prefix.system.len() + h.prefix.tools_json.iter().map(|t| t.len()).sum::<usize>();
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
        prefix <= head_bytes + LATE_TIER_BYTES,
        "a fresh session's first request is {prefix} bytes ({} system + {} tools) against a fixed \
         head of {head_bytes} bytes and a {LATE_TIER_BYTES}-byte late budget: a note the prompt \
         cannot hold belongs behind `notes list`/`notes search`, not in message 0",
        system.len(),
        tools.iter().map(|t| t.len()).sum::<usize>(),
    );
}
