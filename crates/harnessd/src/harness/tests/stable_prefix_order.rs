//! The prompt prefix is ordered most-stable-first: fixed instructions and tool schemas, then
//! the project's instruction index (repository-relative), then session-volatile lines. Two
//! sessions of one role in different worktrees must share the bytes up to tier 2, and a new
//! note must only change tier 3.

use super::*;

struct Dir(std::path::PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-stable-order-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("a fixture directory");
        Dir(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type CapturedRounds = Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

#[derive(Clone, Default)]
struct Captured(CapturedRounds);

impl Captured {
    fn first(&self) -> (String, Vec<String>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .first()
            .cloned()
            .expect("a turn was recorded")
    }
}

struct Recorded(Captured);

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

fn project_notes_for(
    workspace: &std::path::Path,
    notes_home: &std::path::Path,
) -> std::path::PathBuf {
    let mut cfg = Config::for_this_box(workspace);
    cfg.notes_home = Some(notes_home.to_path_buf());
    cfg.project_notes()
}

fn open_capturing(
    workspace: &std::path::Path,
    db: &std::path::Path,
    id: &str,
    scratch: &std::path::Path,
    notes_home: &std::path::Path,
) -> (Harness, Captured) {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = crate::dialect::Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.store = Some(db.to_path_buf());
    cfg.session_id = id.into();
    cfg.session_scratch = Some(scratch.to_path_buf());
    cfg.notes_home = Some(notes_home.to_path_buf());
    cfg.seat = crate::config::Seat::Coder;
    cfg.allow_bash = true;
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let cap = Captured::default();
    h.provider = Some(Box::new(Recorded(cap.clone())));
    h.submit_operator("hello").expect("the turn runs");
    (h, cap)
}

fn rendered_prefix(h: &Harness) -> String {
    let wiring = crate::dialect::Dialect::Qwen.wiring(None);
    let spans = wiring.renderer.render(&h.prefix, &[]);
    letibot_dialect::spans_to_string(&spans)
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

fn big_agents() -> String {
    let mut s = String::from("# Rules\n\n");
    s.push_str(&"always check the worktree before writing a file ".repeat(80));
    s.push_str(".\n");
    s
}

/// Two sessions of the same role in two worktrees: the rendered prompt (all instructions and
/// every tool schema) is byte-identical up to the end of tier 2, and their scratch/workspace/
/// notes lines appear only after it.
#[test]
fn two_worktrees_share_the_prefix_through_tier_two_and_differ_only_late() {
    let a = Dir::new("wt-a");
    let b = Dir::new("wt-b");
    let store = Dir::new("store");
    let notes = Dir::new("notes");
    let db = store.path().join("sessions.db");
    for (dir, scratch, id) in [
        (a.path(), a.path().join("scratch"), "s-order-a"),
        (b.path(), b.path().join("scratch"), "s-order-b"),
    ] {
        std::fs::write(dir.join("AGENTS.md"), big_agents()).unwrap();
        let pnotes = project_notes_for(dir, notes.path());
        std::fs::create_dir_all(&pnotes).unwrap();
        std::fs::write(
            pnotes.join("shared-note.md"),
            "# Shared\n\nsame note in both.\n",
        )
        .unwrap();
        let _ = (scratch, id);
    }

    let (ha, ca) = open_capturing(
        a.path(),
        &db,
        "s-order-a",
        &a.path().join("scratch"),
        notes.path(),
    );
    let (hb, cb) = open_capturing(
        b.path(),
        &db,
        "s-order-b",
        &b.path().join("scratch"),
        notes.path(),
    );

    assert_eq!(
        ha.prefix.system, hb.prefix.system,
        "the shared tiers must be byte-identical across worktrees"
    );
    assert_eq!(
        ha.prefix.tools_json, hb.prefix.tools_json,
        "the tool schemas are tier 1 and identical"
    );
    assert_eq!(
        ha.prefix_id, hb.prefix_id,
        "the stable_prefix id is shared when tiers 1 and 2 match"
    );
    assert!(
        ha.prefix.system.contains("### AGENTS.md —"),
        "the AGENTS index is keyed by the repository-relative path: {}",
        &ha.prefix.system[..ha.prefix.system.len().min(400)]
    );
    assert!(
        !ha.prefix.system.contains(&a.path().display().to_string()),
        "no worktree path leaks into the shared prefix"
    );
    assert!(
        ha.prefix
            .system
            .contains("You are a careful software engineering assistant"),
        "tier 1 instructions are in the shared prefix"
    );

    let ra = rendered_prefix(&ha);
    let rb = rendered_prefix(&hb);
    assert_eq!(
        ra, rb,
        "the rendered prompt through tier 2, tools included, is byte-identical"
    );
    for tool in &ha.prefix.tools_json {
        assert!(
            ra.contains(tool.as_str()),
            "the common prefix covers every tool schema"
        );
    }

    let (sa, tools_a) = ca.first();
    let (sb, tools_b) = cb.first();
    assert_eq!(tools_a, tools_b, "the tool schemas are identical");
    let shared = ha.prefix.system.len();
    for (s, ws, id) in [(&sa, a.path(), "s-order-a"), (&sb, b.path(), "s-order-b")] {
        assert_eq!(
            &s[..shared.min(s.len())],
            ha.prefix.system.as_str(),
            "the session's system starts with the shared prefix"
        );
        let ws_at = s.find(&ws.display().to_string()).expect("workspace path");
        let id_at = s.find(id).expect("session id");
        let scratch_at = s
            .find("Your scratch directory is `")
            .expect("the scratch section");
        assert!(
            ws_at >= shared && id_at >= shared && scratch_at >= shared,
            "session-specific lines (ws {ws_at}, id {id_at}, scratch {scratch_at}) must appear \
             only after the shared prefix ({shared})"
        );
    }
    assert!(
        sa.contains("Your scratch directory is"),
        "the scratch section is still seen by the model"
    );
    assert!(
        sa.contains("shared-note.md"),
        "the notes listing is still seen by the model"
    );
}

/// A note written between two sessions changes only tier 3: the shared prefix bytes and the
/// stable_prefix id stay the same.
#[test]
fn a_new_note_changes_nothing_before_tier_three() {
    let ws = Dir::new("ws-note");
    let store = Dir::new("store-note");
    let notes = Dir::new("notes-note");
    let db = store.path().join("sessions.db");
    std::fs::write(ws.path().join("AGENTS.md"), big_agents()).unwrap();
    let pnotes = project_notes_for(ws.path(), notes.path());
    std::fs::create_dir_all(&pnotes).unwrap();
    std::fs::write(pnotes.join("note-one.md"), "# One\n\nfirst note.\n").unwrap();

    let (h1, c1) = open_capturing(
        ws.path(),
        &db,
        "s-note-one",
        &ws.path().join("scratch-1"),
        notes.path(),
    );
    std::fs::write(pnotes.join("note-two.md"), "# Two\n\nsecond note.\n").unwrap();
    let (h2, c2) = open_capturing(
        ws.path(),
        &db,
        "s-note-two",
        &ws.path().join("scratch-2"),
        notes.path(),
    );

    assert_eq!(
        h1.prefix.system, h2.prefix.system,
        "a new note changes nothing in tiers 1 or 2"
    );
    assert_eq!(
        h1.prefix_id, h2.prefix_id,
        "the stable_prefix id is unchanged by a tier-3 note"
    );
    assert_eq!(
        h1.prefix.tools_json, h2.prefix.tools_json,
        "tools are stable"
    );
    let (s1, _) = c1.first();
    let (s2, _) = c2.first();
    let shared = h1.prefix.system.len();
    assert!(
        common_prefix_len(&s1, &s2) >= shared,
        "the two sessions agree over the whole shared prefix"
    );
    assert_eq!(&s1[..shared], h1.prefix.system.as_str());
    assert_eq!(&s2[..shared], h2.prefix.system.as_str());
    assert!(
        s1[shared..].contains("note-one.md") && !s1[shared..].contains("note-two.md"),
        "the first session sees only the note that existed when it opened"
    );
    assert!(
        s2[shared..].contains("note-one.md") && s2[shared..].contains("note-two.md"),
        "the second session sees the new note after the tier boundary"
    );
}
