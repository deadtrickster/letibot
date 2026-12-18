//! R602: the prompt head - the first system message and the tools JSON - is one byte string per
//! letibot version, the same in every session on every box. Everything per-project, per-session,
//! per-seat or per-box rides in the later message (the late tier, after the marker).

use super::*;

/// The golden hash of the head this version ships: `system` + NUL + each tools JSON entry joined
/// by NUL. A deliberate change to the base prompt or a tool schema updates this constant, so a
/// stray per-session string in the head cannot pass unnoticed.
/// R603: the `working` section gained the ask-don't-dig rule for an unsettled operator referent.
/// R606: the room tool's head schema now names the one printed handle (`room_who`, `name@box`).
/// R613: `task_start`'s `base` now defaults to the repository's queue target, not HEAD.
const HEAD_SHA256_PIN: &str = "dfc0f6fc1a73518e0f658dc3f60e423b91bfe1b68355ab22eebc25fd126b433b";

struct Dir(std::path::PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-head-{tag}-{}-{}",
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

type Rounds = Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

#[derive(Clone, Default)]
struct Recorded(Rounds);

impl Recorded {
    fn head(&self) -> (String, Vec<String>) {
        let rounds = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (system, tools) = rounds.first().expect("a turn was recorded");
        let (shared, _) = letibot_transcript::split_late_system(system);
        (shared.to_string(), tools.clone())
    }
}

struct Stub(Recorded);

impl letibot_backend::MessagesBackend for Stub {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "fleet"
    }
    fn model(&self) -> &str {
        "fleet-180b"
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

struct Session {
    workspace: std::path::PathBuf,
    id: String,
    scratch: std::path::PathBuf,
    notes: std::path::PathBuf,
    providers: std::path::PathBuf,
    seat: crate::config::Seat,
    allow_bash: bool,
    web_search: Option<&'static str>,
    subagent: bool,
    worktree: bool,
}

fn open(s: &Session) -> (Harness, Recorded) {
    std::fs::create_dir_all(&s.workspace).expect("a workspace");
    std::fs::create_dir_all(&s.scratch).expect("a scratch dir");
    if s.worktree {
        std::fs::write(s.workspace.join(".git"), "gitdir: /nowhere\n").expect("a worktree marker");
    }
    std::fs::write(
        s.workspace.join("AGENTS.md"),
        format!("# Rules for {}\n\none project's own words\n", s.id),
    )
    .expect("an AGENTS file");
    std::fs::create_dir_all(&s.notes).expect("a notes dir");
    let db = s.scratch.parent().unwrap().join("sessions.db");
    let mut cfg = Config::for_this_box(&s.workspace);
    at_always_ask(&mut cfg);
    cfg.dialect = crate::dialect::Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.store = Some(db);
    cfg.session_id = s.id.clone();
    cfg.session_scratch = Some(s.scratch.clone());
    cfg.notes_home = Some(s.notes.clone());
    cfg.providers_file = Some(s.providers.clone());
    cfg.seat = s.seat;
    cfg.allow_bash = s.allow_bash;
    cfg.web_search = s.web_search.map(str::to_string);
    cfg.unconfined = true;
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    // The project notes live under the notes checkout's project key, not at the checkout root.
    let pnotes = cfg.project_notes();
    std::fs::create_dir_all(&pnotes).expect("the project's notes dir");
    std::fs::write(
        pnotes.join("note-one.md"),
        format!("# Note for {}\n\nproject notes listing\n", s.id),
    )
    .expect("a note");
    if s.subagent {
        cfg.parent_session_id = Some("s-head-parent".into());
    }
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&s.id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let rec = Recorded::default();
    h.provider = Some(Box::new(Stub(rec.clone())));
    h.submit_operator("hello").expect("the turn answers");
    (h, rec)
}

fn sha256_head(system: &str, tools: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(system.as_bytes());
    h.update([0]);
    for tool in tools {
        h.update(tool.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_head_is_byte_identical_across_sessions() {
    let a = Dir::new("project-a");
    let b = Dir::new("project-b");
    let scratch = Dir::new("scratch");
    std::fs::create_dir_all(scratch.path()).unwrap();

    // Box A: one door, a Brave key and a web search seat.
    let own_a = OwnBox::new(
        "r602-head-a",
        "# providers\n[brave]\nkey = \"test-brave-key\"\n\n\
         [provider.doora]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"m-door-a\"\nhosting = \"self\"\n",
    );
    let mut heads: Vec<(&str, String, Vec<String>)> = Vec::new();
    let mut lates: Vec<(&str, String)> = Vec::new();
    {
        let s = Session {
            workspace: a.path().to_path_buf(),
            id: "s-head-a".into(),
            scratch: scratch.path().join("a"),
            notes: a.path().join("notes"),
            providers: own_a.providers().to_path_buf(),
            seat: crate::config::Seat::Coder,
            allow_bash: true,
            web_search: Some("brave"),
            subagent: false,
            worktree: false,
        };
        let (h, rec) = open(&s);
        let (system, tools) = rec.head();
        assert_eq!(system, h.prefix.system, "a: the turn sent the head");
        assert_eq!(
            tools, h.prefix.tools_json,
            "a: the turn sent the head tools"
        );
        heads.push(("project a, coder, box a", system, tools));
        lates.push(("project a, coder, box a", h.late_system().to_string()));
    }
    {
        let s = Session {
            workspace: a.path().join("pkg-wt"),
            id: "s-head-wt".into(),
            scratch: scratch.path().join("wt"),
            notes: a.path().join("notes"),
            providers: own_a.providers().to_path_buf(),
            seat: crate::config::Seat::Coder,
            allow_bash: false,
            web_search: None,
            subagent: false,
            worktree: true,
        };
        let (h, rec) = open(&s);
        let (system, tools) = rec.head();
        assert_eq!(system, h.prefix.system, "worktree: the turn sent the head");
        assert_eq!(
            tools, h.prefix.tools_json,
            "worktree: the turn sent the head tools"
        );
        heads.push((
            "project a, package worktree, coder, no shell",
            system,
            tools,
        ));
        lates.push((
            "project a, package worktree, coder, no shell",
            h.late_system().to_string(),
        ));
    }
    drop(own_a);

    // Box B: a different door list and no Brave key.
    let own_b = OwnBox::new(
        "r602-head-b",
        "[provider.doorb]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:10/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"m-door-b\"\nhosting = \"self\"\n",
    );
    {
        let s = Session {
            workspace: b.path().to_path_buf(),
            id: "s-head-b".into(),
            scratch: scratch.path().join("b"),
            notes: b.path().join("notes"),
            providers: own_b.providers().to_path_buf(),
            seat: crate::config::Seat::Leticode,
            allow_bash: true,
            web_search: None,
            subagent: false,
            worktree: false,
        };
        let (h, rec) = open(&s);
        let (system, tools) = rec.head();
        assert_eq!(system, h.prefix.system, "b: the turn sent the head");
        assert_eq!(
            tools, h.prefix.tools_json,
            "b: the turn sent the head tools"
        );
        heads.push(("project b, operator head, box b", system, tools));
        lates.push((
            "project b, operator head, box b",
            h.late_system().to_string(),
        ));
    }
    {
        let s = Session {
            workspace: b.path().to_path_buf(),
            id: "s-head-child".into(),
            scratch: scratch.path().join("child"),
            notes: b.path().join("notes"),
            providers: own_b.providers().to_path_buf(),
            seat: crate::config::Seat::Coder,
            allow_bash: true,
            web_search: None,
            subagent: true,
            worktree: false,
        };
        let (h, rec) = open(&s);
        let (system, tools) = rec.head();
        assert_eq!(system, h.prefix.system, "child: the turn sent the head");
        assert_eq!(
            tools, h.prefix.tools_json,
            "child: the turn sent the head tools"
        );
        heads.push(("project b, child session, box b", system, tools));
        lates.push((
            "project b, child session, box b",
            h.late_system().to_string(),
        ));
    }
    drop(own_b);

    let (first_label, first_system, first_tools) = &heads[0];
    for (label, system, tools) in &heads[1..] {
        assert_eq!(
            system,
            first_system,
            "{label} differs from {first_label} in the first system message: at byte {}",
            system
                .bytes()
                .zip(first_system.bytes())
                .take_while(|(a, b)| a == b)
                .count()
        );
        assert_eq!(
            tools, first_tools,
            "{label} differs from {first_label} in the tools JSON"
        );
    }
    // Nothing per-project, per-session or per-box is in the head; each is in its session's late
    // tier.
    for (label, late) in &lates {
        if !label.contains("child") {
            assert!(
                late.contains("### AGENTS.md"),
                "{label}: the project's AGENTS note is in the late tier: {late:?}"
            );
        }
        assert!(
            late.contains("note-one.md"),
            "{label}: the notes listing is in the late tier"
        );
        assert!(
            late.contains("Bash in this session:"),
            "{label}: the bash policy is in the late tier"
        );
        assert!(
            late.contains("The doors this box can answer on"),
            "{label}: the box's doors are in the late tier"
        );
    }
    for volatile in [
        "s-head-",
        "/letibot-head-",
        "### AGENTS.md",
        "The doors this box can answer on",
        "Bash in this session:",
        "m-door-a",
        "m-door-b",
        "doora",
        "doorb",
    ] {
        assert!(
            !first_system.contains(volatile),
            "the head carries {volatile:?}:\n{first_system}"
        );
    }
    for tool in first_tools {
        for volatile in ["m-door-a", "m-door-b", "doora", "doorb", "/letibot-head-"] {
            assert!(
                !tool.contains(volatile),
                "a tool schema carries {volatile:?}: {tool}"
            );
        }
    }
    assert_eq!(
        sha256_head(first_system, first_tools),
        HEAD_SHA256_PIN,
        "the head changed: update HEAD_SHA256_PIN if the change is deliberate"
    );
}

/// R603: an operator line whose referent is not settled is answered by asking, not by digging.
#[test]
fn the_head_says_to_ask_about_an_unresolved_referent() {
    let head = crate::config::head_system();
    assert!(
        head.contains("offering the likely meanings as options"),
        "the head has no rule for an operator line whose referent is unsettled:\n{head}"
    );
    assert!(
        head.contains("Never search transcripts, rooms, screens or the filesystem for it."),
        "the head's unresolved-referent rule does not forbid the dig:\n{head}"
    );
}
