//! A session's message 0 is frozen, and a daemon that would now compose a different one has
//! something to say about it.
//!
//! The byte vocabulary throughout: a `Harness` renders its prefix at open, and a fixture that asked
//! for a GGUF was `None` in every build without `--features local` - so every landing check and every
//! session run reported `ok` for a suite that had returned at its first line. Nothing here
//! needs a model, a server or a GGUF.

use std::sync::Arc;

use letibot_harnessd::config::Config;
use letibot_harnessd::config::Seat;
use letibot_harnessd::harness::ForkTail;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Registry;
use letibot_turn::CompactionOutcome;

/// A directory that removes itself, so the fixtures here never compete for a name under `/tmp`.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "harnessd-prefix-{name}-{}-{}-{}",
            std::process::id(),
            letibot_harnessd::config::now_ns(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("temp dir");
        TempDir(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(store: &std::path::Path, session_id: &str, workspace: &std::path::Path) -> Config {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = Dialect::Qwen;
    // These fixtures supply what they assert about, and nothing the laptop happens to be
    // configured for.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // No model server is reached by anything here; an endpoint that does not answer is the expected
    // state and not one worth a retry ladder.
    cfg.http_retries = 0;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    // The byte vocabulary: no GGUF, so no build can skip these by not having `local`.
    cfg.vocab_gguf = None;
    cfg
}

/// The operator's project modes are not this test's business. A resumed session applies the row
/// for its workspace, and on a developer's box that is whatever the laptop is configured for.
fn empty_modes(parts: Parts) -> Parts {
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    parts
}

/// Open one session in a registry that holds it, which is what a daemon does and what the
/// sentence needs: the harness leaves it in the entry, and an entry is only there for a
/// session the registry knows.
fn opened(cfg: &Config, parts: &Parts) -> (Harness, Arc<Registry>) {
    let hub = Hub::new(&cfg.session_id);
    let registry = Registry::of(hub.clone());
    let h = Harness::open_with_registry(parts, cfg.clone(), hub, None, None, registry.clone())
        .expect("the session must open");
    (h, registry)
}

/// The sentence an attaching head would be told, or `None` for silence. This is the same read
/// `server::seat_in` makes before it publishes.
fn stale(registry: &Registry, session_id: &str) -> Option<String> {
    registry.stale_prefix(session_id)
}

/// One row, so the next open RESUMES. `resumed` requires a session with rows behind it, and a
/// fork is how a session gets one without a model: `fork_to_summary` writes a new transcript under
/// the prefix the conversation is already speaking.
fn seed(h: &mut Harness) {
    let outcome = CompactionOutcome {
        turn_id: format!("{}#seed", h.transcript_id()),
        summary: "the work so far, written down so this session has a row to resume".into(),
        tool_calls: 0,
        truncated: false,
        cached_tokens: 0,
        reusable: 0,
        generated_tokens: 0,
        budget: None,
        fidelity: None,
    };
    h.fork_to_summary(&outcome, None, None, ForkTail::NONE)
        .expect("the seed fork must land");
}

fn tool_name(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| {
            v.pointer("/function/name")
                .and_then(|n| n.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// the fixed head: the build's one system text and the tool names of `head::schemas`.
fn assert_the_fixed_head(system: &str) {
    assert_eq!(
        system,
        letibot_harnessd::config::head_system(),
        "the head system is the build's one fixed prompt"
    );
    assert!(
        letibot_tools::head::names().contains("bash")
            && letibot_tools::head::names().contains("read"),
        "the head tool set is the build's fixed head::schemas set"
    );
}

/// Rewrite the stored stable_prefix rows' tools_json as an earlier build would have written them,
/// and clear the session's cached fingerprint so the reopen judges the stored bytes themselves.
fn stage_stored_tools(
    store_path: &std::path::Path,
    session_id: &str,
    mut edit: impl FnMut(&mut Vec<String>),
) {
    let store = letibot_tokencore::store::Store::open(store_path).expect("the store");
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
            letibot_tokencore::rusqlite::params![session_id],
        )
        .expect("the cached fingerprint cleared");
}

/// The unchanged case says nothing, and the changed one names the remedy. Both halves in
/// one test on purpose
#[test]
fn an_unchanged_prompt_is_silent_and_a_changed_one_names_reseat() {
    let dir = TempDir::new("instructions");
    let ws = TempDir::new("ws-instructions");
    let store = dir.path().join("sessions.db");
    let session_id = "prefix-instructions";
    let cfg = config(&store, session_id, ws.path());
    let parts = empty_modes(Parts::load(&cfg).expect("the vocabulary must load"));

    {
        let (mut h, _registry) = opened(&cfg, &parts);
        seed(&mut h);
    }

    // (1) The same composition, opened again: a resume, and nothing to say about it.
    let (h, registry) = opened(&cfg, &parts);
    assert!(
        h.resumed().is_some(),
        "the seeded session must resume, or the comparison never runs"
    );
    assert_eq!(
        stale(&registry, session_id),
        None,
        "an unchanged prefix must be silent — a notice here is the nuisance that gets \
         the real one skipped"
    );

    // (2) The instructions change - the `--system` case. The harness above goes first, and
    // that is a rule rather than tidiness
    drop(h);
    drop(registry);
    let mut changed = cfg.clone();
    changed
        .system
        .push_str("\n\nA new instruction that arrived after this session was seated.");
    let (mut h, registry) = opened(&changed, &parts);
    assert!(
        h.resumed().is_some(),
        "a changed prompt is a reason to SAY something, never to refuse the resume"
    );
    let said = stale(&registry, session_id).expect("a changed prompt must be said");
    assert!(said.contains(session_id), "it names the session: {said}");
    assert!(
        said.contains("was seated"),
        "and when it was seated, the launcher's own register: {said}"
    );
    assert!(
        said.contains("the system instructions"),
        "and what moved: {said}"
    );
    assert!(
        said.contains("`/reseat`"),
        "and the remedy BY NAME, which is the whole point of the sentence: {said}"
    );
    // The session kept the prefix it was created with, and the notice is a fact about it
    // rather than a claim that the daemon moved it: the resume came back on the fork the seed
    // wrote, under the prefix that fork opened with.
    assert_eq!(
        h.transcript_id(),
        format!("{session_id}#t1"),
        "the resume must replay the stored prefix, not fork onto the new one"
    );

    // (3) A re-seat takes the sentence away, because it stops being true: `/reseat` forks the
    // conversation onto the prompt this daemon composes now, so a head attaching afterwards
    // must not be told the session is speaking an older one. Through the door a bare `/reseat`
    // runs: a fork handed an empty summary and no tail is refused, since it would drop every row
    // with nothing standing in for them, and a re-seat carries all of them.
    let seated = h.transcript_id().to_string();
    let rows = h.items().len();
    let reseated = h.reingest().expect("the re-seat must land");
    assert!(
        h.config().system.contains("A new instruction"),
        "the prompt this daemon seats now is the one the re-seat lands on"
    );
    assert_eq!(
        reseated.fork.parent_id, seated,
        "the fork leaves the transcript that was"
    );
    assert_eq!(
        reseated.fork.tail_items, rows,
        "and carries the conversation whole"
    );
    assert_eq!(
        h.items().len(),
        rows + 1,
        "every row, under the one line that says nothing was summarised: {:?}",
        h.items()
    );
    assert_eq!(
        stale(&registry, session_id),
        None,
        "a re-seated session speaks the seated prompt, so the notice has stopped being true"
    );
}

/// A tool schema that changed is named as a schema, and a tool that merely ARRIVED is named
/// as added. The head tool set is fixed per build, so the older build's stored prefix is staged
/// without `bash`: this build's head names it as arrived.
#[test]
fn a_tool_that_arrived_is_named_in_the_sentence() {
    let dir = TempDir::new("tools");
    let ws = TempDir::new("ws-tools");
    let store = dir.path().join("sessions.db");
    let session_id = "prefix-tools";
    let mut cfg = config(&store, session_id, ws.path());
    cfg.seat = Seat::Leticode;
    cfg.seat_overlay = Some(letibot_harnessd::config::SeatOverlay::default());
    let parts = empty_modes(Parts::load(&cfg).expect("the vocabulary must load"));

    {
        let (mut h, _registry) = opened(&cfg, &parts);
        assert_the_fixed_head(&h.config().system);
        seed(&mut h);
    }

    // The older build's head the stored prefix came from named no bash; this build's fixed head
    // names it, so the difference is a tool that arrived.
    stage_stored_tools(&store, session_id, |tools| {
        tools.retain(|t| tool_name(t) != "bash")
    });
    let (h, registry) = opened(&cfg, &parts);
    assert!(h.resumed().is_some(), "the seeded session resumes");
    assert_the_fixed_head(&h.config().system);
    let said = stale(&registry, session_id).expect("a changed tool list must be said");
    assert!(
        said.contains("the tool schemas"),
        "the tool list is what moved: {said}"
    );
    assert!(
        said.contains("bash"),
        "and the tool is named, which is the half a reader acts on: {said}"
    );
    assert!(said.contains("`/reseat`"), "{said}");
    // And the instructions are NOT claimed to have moved. One sentence that named both would
    // send a reader to `prompts.toml` for a change that is not there.
    assert!(
        !said.contains("the system instructions"),
        "the instructions did not move and must not be blamed: {said}"
    );
}

/// A note written between two opens is not a stale prefix and never enters the head: the head is
/// the build's one fixed text, and the notes index lives in the late tier, which a resume speaks as
/// it was first sent and only a fork (a compaction, a re-seat) composes anew.
#[test]
fn a_note_written_between_two_opens_is_not_a_stale_prefix() {
    let dir = TempDir::new("notes");
    let ws = TempDir::new("ws-notes");
    let store = dir.path().join("sessions.db");
    let session_id = "prefix-notes";
    let base = config(&store, session_id, ws.path());
    let parts = empty_modes(Parts::load(&base).expect("the vocabulary must load"));

    std::fs::write(
        ws.path().join("AGENTS.md"),
        "note-one: the first generation\n",
    )
    .expect("fixture AGENTS.md");
    // Composed at open, for the seated tools, the way `Sessions` opens every session.
    let mut first = base.clone();
    first.seat_overlay = Some(letibot_harnessd::config::SeatOverlay::default());
    let was_system = {
        let (mut h, _registry) = opened(&first, &parts);
        assert_eq!(
            h.config().system,
            letibot_harnessd::config::head_system(),
            "the head is the build's fixed prompt"
        );
        assert!(
            h.late_system().contains("note-one"),
            "the fixture must actually carry the note it wrote in its late tier"
        );
        seed(&mut h);
        h.config().system.clone()
    };

    // The edit. A nonce, so the two generations cannot be confused by shared words.
    std::fs::write(
        ws.path().join("AGENTS.md"),
        "note-two: a later generation\n",
    )
    .expect("edited AGENTS.md");
    let mut second = base.clone();
    second.seat_overlay = Some(letibot_harnessd::config::SeatOverlay::default());

    let (mut h, registry) = opened(&second, &parts);
    assert!(h.resumed().is_some(), "the second open resumes");
    assert_eq!(
        h.config().system,
        was_system,
        "a resume speaks the one fixed head, not a recomposed one"
    );
    assert!(
        !h.config().system.contains("note-one") && !h.config().system.contains("note-two"),
        "no project note is in the head: {}",
        h.config().system
    );
    assert_eq!(
        stale(&registry, session_id),
        None,
        "a note is not a stale prefix: it lives in the late tier, never in the head"
    );

    // Neither the resume nor a probe for a rebuild moves the late tier: only the fork does.
    h.reseat_target().expect("the rebuild seam");
    assert!(
        h.late_system().contains("note-one") && !h.late_system().contains("note-two"),
        "the late tier is the one the conversation was sent: {}",
        h.late_system()
    );
    assert_eq!(
        h.config().system,
        was_system,
        "and the head stays the one fixed text"
    );
}

/// A head attached BEFORE the harness opens is told, live, after the restored rows.
#[test]
fn a_head_attached_before_the_harness_opens_is_told_after_the_restored_rows() {
    let dir = TempDir::new("boot-window");
    let ws = TempDir::new("ws-boot-window");
    let store = dir.path().join("sessions.db");
    let session_id = "prefix-boot-window";
    let cfg = config(&store, session_id, ws.path());
    let parts = empty_modes(Parts::load(&cfg).expect("the vocabulary must load"));
    {
        let (mut h, _registry) = opened(&cfg, &parts);
        seed(&mut h);
    }

    // The restart: a build that composes a different prompt for the same seat.
    let mut changed = cfg.clone();
    changed
        .system
        .push_str("\n\nA new instruction that arrived after this session was seated.");

    // The session is registered and a head is on it before anything is opened - the
    // reconnecting TUI, in the daemon's boot window.
    let hub = Hub::new(session_id);
    let registry = Registry::of(hub.clone());
    let head = hub.attach(
        "tui",
        "operator",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    assert_eq!(
        registry.stale_prefix(session_id),
        None,
        "the fixture is the boot window: nothing has compared anything yet"
    );

    let h = Harness::open_with_registry(&parts, changed, hub.clone(), None, None, registry)
        .expect("the session must open");
    assert!(h.resumed().is_some(), "the seeded session resumes");

    // The settings the open publishes are pushed to this head too, on the side channel, so the
    // frames are drained and the events are the batch this test is about.
    let events = loop {
        match hub.next_batch(&head.head_id, 1_000_000) {
            letibot_sessionlog::hub::Delivery::Events(b) => break b.events().to_vec(),
            letibot_sessionlog::hub::Delivery::Frames(_) => {}
            other => panic!("the head attached before the open must be fed live, got {other:?}"),
        }
    };
    let at = |want: &dyn Fn(&letibot_sessionlog::SessionEvent) -> bool| {
        events.iter().rposition(|e| want(&e.event))
    };
    let told = at(&|e| {
        matches!(e, letibot_sessionlog::SessionEvent::Warning { code, detail, .. }
            if code == "prefix_stale" && detail.contains("`/reseat`"))
    })
    .unwrap_or_else(|| {
        panic!(
            "a head watching when the harness opened was never offered `/reseat` — it would \
             hear it only on its next attach, which is the operator's \"but later\""
        )
    });
    let last_row = at(&|e| {
        matches!(
            e,
            letibot_sessionlog::SessionEvent::TranscriptAppended { .. }
        )
    })
    .expect("the resume republishes the stored conversation to a head already watching");
    assert!(
        told > last_row,
        "the offer must follow the restored rows, or the head files it at a seam above the \
         whole conversation: offer at {told}, last row at {last_row}"
    );
}

/// Open with a head already attached and return the `prefix_stale` warning it was sent, if any.
/// The head is the reader the disclosure is for, so the test reads what reached it.
fn stale_warning_on_open(parts: &Parts, cfg: &Config) -> Option<String> {
    let hub = Hub::new(&cfg.session_id);
    let registry = Registry::of(hub.clone());
    let head = hub.attach(
        "tui",
        "operator",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    let h = Harness::open_with_registry(parts, cfg.clone(), hub.clone(), None, None, registry)
        .expect("the session must open");
    assert!(h.resumed().is_some(), "the seeded session resumes");
    let events = loop {
        match hub.next_batch(&head.head_id, 1_000_000) {
            letibot_sessionlog::hub::Delivery::Events(b) => break b.events().to_vec(),
            letibot_sessionlog::hub::Delivery::Frames(_) => {}
            other => panic!("the attached head must be fed live, got {other:?}"),
        }
    };
    events.into_iter().find_map(|e| match e.event {
        letibot_sessionlog::SessionEvent::Warning { code, detail, .. }
            if code == "prefix_stale" =>
        {
            Some(detail)
        }
        _ => None,
    })
}

/// A resume whose stored prompt names a tool this build no longer has says which ones are gone,
/// through the warning table's `prefix_stale`; a resume with the same head tools says nothing.
#[test]
fn a_resume_with_a_tool_removed_names_it_and_the_same_tools_say_nothing() {
    let dir = TempDir::new("tools-gone");
    let ws = TempDir::new("ws-tools-gone");
    let store = dir.path().join("sessions.db");
    let session_id = "prefix-tools-gone";
    let mut cfg = config(&store, session_id, ws.path());
    cfg.seat_overlay = Some(letibot_harnessd::config::SeatOverlay::default());
    let parts = empty_modes(Parts::load(&cfg).expect("the vocabulary must load"));

    {
        let (mut h, _registry) = opened(&cfg, &parts);
        assert_the_fixed_head(&h.config().system);
        seed(&mut h);
    }

    assert_eq!(
        stale_warning_on_open(&parts, &cfg),
        None,
        "the same head tools on resume must be silent"
    );

    // An earlier build's head carried a tool this one does not.
    let retired = serde_json::json!({
        "type": "function",
        "function": {
            "name": "retired_tool",
            "description": "a tool an earlier build seated",
            "parameters": {"type": "object"}
        }
    })
    .to_string();
    stage_stored_tools(&store, session_id, |tools| tools.push(retired.clone()));
    let said = stale_warning_on_open(&parts, &cfg).expect("a removed tool must be said");
    let gone = said
        .split(". ")
        .find(|s| s.starts_with("In the prompt but not seated here"))
        .unwrap_or_else(|| panic!("the removed half is its own clause: {said}"));
    assert!(gone.contains("retired_tool"), "and names the tool: {said}");
    assert!(
        !said.contains("Seated here but not in this conversation's prompt"),
        "nothing was added, so nothing is claimed added: {said}"
    );
}
