//! The prompt head - the first system message and the tools JSON - is one byte string per
//! letibot version, the same in every session on every box. Everything per-project, per-session,
//! per-seat or per-box rides in the later message (the late tier, after the marker).

use super::*;

/// The golden hash of the head this version ships: `system` + NUL + each tools JSON entry joined
/// by NUL. A deliberate change to the base prompt or a tool schema updates this constant, so a
/// stray per-session string in the head cannot pass unnoticed.
const HEAD_SHA256_PIN: &str = "dc61835b7db09caccd71d73003e91d9996ee32157714ee0619c07ce01ad7da30";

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

/// One fixture for every real open path the test below walks - its own workspace, store,
/// scratch, notes checkout and AGENTS.md, and the seat overlay the path would set.
#[allow(clippy::too_many_arguments)]
fn r614_fixture(
    ws: &std::path::Path,
    scratch: &std::path::Path,
    notes: &std::path::Path,
    providers: &std::path::Path,
    id: &str,
    seat: crate::config::Seat,
    allow_bash: bool,
    subagent: bool,
    worktree: bool,
    overlay: Option<crate::config::SeatOverlay>,
) -> Config {
    std::fs::create_dir_all(ws).expect("a workspace");
    std::fs::create_dir_all(scratch.join("run")).expect("a scratch dir");
    if worktree {
        std::fs::write(ws.join(".git"), "gitdir: /nowhere\n").expect("a worktree marker");
    }
    std::fs::write(
        ws.join("AGENTS.md"),
        format!("# Rules for {id}\n\nproject {id} own words\n"),
    )
    .expect("an AGENTS file");
    std::fs::create_dir_all(notes).expect("a notes dir");
    let mut cfg = Config::for_this_box(ws);
    at_always_ask(&mut cfg);
    cfg.dialect = crate::dialect::Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.store = Some(scratch.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.session_scratch = Some(scratch.join("run"));
    cfg.notes_home = Some(notes.to_path_buf());
    cfg.providers_file = Some(providers.to_path_buf());
    cfg.seat = seat;
    cfg.allow_bash = allow_bash;
    cfg.web_search = None;
    cfg.unconfined = true;
    cfg.seat_overlay = overlay;
    let pnotes = cfg.project_notes();
    std::fs::create_dir_all(&pnotes).expect("the project's notes dir");
    std::fs::write(
        pnotes.join(format!("note-{id}.md")),
        format!("# Note {id}\n\nproject note for {id}\n"),
    )
    .expect("a note");
    if subagent {
        cfg.parent_session_id = Some("s-r614-parent".into());
    }
    cfg
}

/// The real paths: the daemon's `open_first_with_seat`, and `open_with_registry` as the
/// package, child and no-overlay paths open.
fn r614_open(cfg: Config) -> (StablePrefix, String) {
    let id = cfg.session_id.clone();
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    (h.prefix.clone(), h.late_system().to_string())
}

fn r614_open_first(cfg: Config) -> (StablePrefix, String) {
    let id = cfg.session_id.clone();
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&id);
    let registry = letibot_sessionlog::registry::Registry::of(hub);
    let mut sessions = crate::sessions::Sessions::open_first_with_seat(&parts, cfg, registry, None)
        .expect("the daemon's first session opens");
    let h = sessions
        .held(&id)
        .expect("the daemon holds its first session");
    (h.prefix.clone(), h.late_system().to_string())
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
        "the head changed ({} bytes of tools JSON): update HEAD_SHA256_PIN if the change is deliberate",
        first_tools.iter().map(String::len).sum::<usize>()
    );
}

/// An operator line whose referent is not settled is answered by asking, not by digging.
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

/// The head is one text per build on every real open path - the operator head session
/// (leticode role), the coder package session, the child task session, a session with no seat
/// overlay, and two projects on two boxes with their own AGENTS.md and notes. Every seat-specific
/// sentence and every note rides in the late tier.
#[test]
fn the_head_is_one_text_on_every_open_path() {
    let a = Dir::new("r614-project-a");
    let b = Dir::new("r614-project-b");
    let scratch = Dir::new("r614-scratch");
    std::fs::create_dir_all(scratch.path()).unwrap();
    let coder = crate::profiles::resolve(&letibot_tools::Profiles::builtins(), "coder")
        .expect("the built-in coder profile");
    let parent_tools = letibot_tools::roles::leticode().tools;
    let coder_overlay =
        || crate::profiles::overlay(Some(coder.clone()), Some(parent_tools.clone()));
    let mut heads: Vec<(String, String, Vec<String>, String)> = Vec::new();
    let own_a = OwnBox::new(
        "r614-head-a",
        "[provider.doora]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"m-door-a\"\nhosting = \"self\"\n",
    );

    // (1) The operator's own head session, through the daemon's real `Sessions::open_first_with_seat`.
    let cfg = r614_fixture(
        a.path(),
        &scratch.path().join("operator"),
        &a.path().join("notes"),
        own_a.providers(),
        "s-r614-operator-a",
        crate::config::Seat::Leticode,
        true,
        false,
        false,
        None,
    );
    let (prefix, late) = r614_open_first(cfg);
    heads.push((
        "operator head session (leticode role), project a".into(),
        prefix.system,
        prefix.tools_json,
        late,
    ));

    // (2) A coder package session in its own worktree.
    let cfg = r614_fixture(
        &a.path().join("pkg-wt"),
        &scratch.path().join("package"),
        &a.path().join("notes"),
        own_a.providers(),
        "s-r614-package-a",
        crate::config::Seat::Coder,
        true,
        false,
        true,
        coder_overlay(),
    );
    let (prefix, late) = r614_open(cfg);
    heads.push((
        "coder package session, project a".into(),
        prefix.system,
        prefix.tools_json,
        late,
    ));

    // (3) A child task session.
    let cfg = r614_fixture(
        &a.path().join("child"),
        &scratch.path().join("child"),
        &a.path().join("notes"),
        own_a.providers(),
        "s-r614-child-a",
        crate::config::Seat::Coder,
        true,
        true,
        false,
        coder_overlay(),
    );
    let (prefix, late) = r614_open(cfg);
    heads.push((
        "child task session, project a".into(),
        prefix.system,
        prefix.tools_json,
        late,
    ));

    // (4) A session opened with no seat overlay.
    let cfg = r614_fixture(
        &a.path().join("no-overlay"),
        &scratch.path().join("no-overlay"),
        &a.path().join("notes"),
        own_a.providers(),
        "s-r614-no-overlay-a",
        crate::config::Seat::Coder,
        true,
        false,
        false,
        None,
    );
    let (prefix, late) = r614_open(cfg);
    heads.push((
        "no seat overlay, project a".into(),
        prefix.system,
        prefix.tools_json,
        late,
    ));
    drop(own_a);

    // (5) A different project on a different box: different AGENTS.md, different notes, different doors.
    let own_b = OwnBox::new(
        "r614-head-b",
        "[provider.doorb]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:10/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"m-door-b\"\nhosting = \"self\"\n",
    );
    let cfg = r614_fixture(
        b.path(),
        &scratch.path().join("operator-b"),
        &b.path().join("notes"),
        own_b.providers(),
        "s-r614-operator-b",
        crate::config::Seat::Leticode,
        true,
        false,
        false,
        None,
    );
    let (prefix, late) = r614_open_first(cfg);
    heads.push((
        "operator head session (leticode role), project b, box b".into(),
        prefix.system,
        prefix.tools_json,
        late,
    ));
    drop(own_b);

    let head = crate::config::head_system();
    let want_tools = letibot_tools::head::names().clone();
    let (first_label, first_system, first_tools, _) = &heads[0];
    for (label, system, tools, late) in &heads {
        assert_eq!(
            system, first_system,
            "{label} differs from {first_label} in the head"
        );
        assert_eq!(tools, first_tools, "{label} differs in the tools JSON");
        assert_eq!(system, &head, "{label}: the head is the build's one head");
        assert_eq!(
            crate::harness::open::tool_schemas(tools)
                .into_keys()
                .collect::<std::collections::BTreeSet<_>>(),
            want_tools,
            "{label}: the tools JSON is the build's fixed head::schemas set"
        );
        for volatile in [
            "You work on a worktree branch",
            "A worktree branch is landed",
            "You are a subagent",
            "### AGENTS.md",
            "[standing-notes-begin]",
            "Rules for s-r614",
            "note-s-r614",
        ] {
            assert!(
                !system.contains(volatile),
                "{label}: the head carries {volatile:?}:\n{system}"
            );
        }
        assert!(
            late.contains("### AGENTS.md"),
            "{label}: the project's AGENTS index is in the late tier: {late:?}"
        );
    }
    let late = |name: &str| {
        heads
            .iter()
            .find(|(label, _, _, _)| label == name)
            .map(|(_, _, _, late)| late.as_str())
            .expect("a recorded session")
    };
    for (label, id) in [
        (
            "operator head session (leticode role), project a",
            "s-r614-operator-a",
        ),
        ("coder package session, project a", "s-r614-package-a"),
        ("child task session, project a", "s-r614-child-a"),
        ("no seat overlay, project a", "s-r614-no-overlay-a"),
        (
            "operator head session (leticode role), project b, box b",
            "s-r614-operator-b",
        ),
    ] {
        assert!(
            late(label).contains(&format!("note-{id}.md")),
            "{label}: its project note is in the late tier: {:?}",
            late(label)
        );
    }
    assert!(
        late("operator head session (leticode role), project a").contains(
            "A worktree branch is landed by the merge queue; never push or merge one yourself."
        ),
        "the operator's seat rules are in its late tier: {:?}",
        late("operator head session (leticode role), project a")
    );
    assert!(
        late("coder package session, project a")
            .contains("You work on a worktree branch: commit your work there."),
        "the worktree sentence is in the package session's late tier: {:?}",
        late("coder package session, project a")
    );
    assert!(
        late("child task session, project a").contains("You are a subagent"),
        "the child sentence is in the child's late tier: {:?}",
        late("child task session, project a")
    );
    assert!(
        late("no seat overlay, project a").contains("note-s-r614-no-overlay-a.md")
            && late("no seat overlay, project a").contains("### AGENTS.md"),
        "a no-overlay session's notes are in its late tier: {:?}",
        late("no seat overlay, project a")
    );
    let a_late = late("operator head session (leticode role), project a");
    let b_late = late("operator head session (leticode role), project b, box b");
    assert!(
        a_late.contains("s-r614-operator-a") && !a_late.contains("s-r614-operator-b"),
        "project a's late tier names project a only: {a_late:?}"
    );
    assert!(
        b_late.contains("s-r614-operator-b") && !b_late.contains("s-r614-operator-a"),
        "project b's late tier names project b only: {b_late:?}"
    );
}

/// A door that asks for the `oneOf` head changes ONE entry of the head, and `Today` is the bytes
/// every build has shipped: a session on a door that says nothing is what `HEAD_SHA256_PIN` above
/// holds, and a session on a door that says `oneof` differs from it in the `room` entry alone.
#[test]
fn a_door_that_asks_for_the_oneof_head_moves_only_the_room_entry() {
    use letibot_tools::builtins::room::RoomShape;
    let wiring = crate::dialect::Dialect::Qwen.wiring(None);
    let registry = letibot_tools::Registry::new();
    let today = crate::harness::open::head_tools_json(&wiring, &registry, RoomShape::Today);
    let oneof = crate::harness::open::head_tools_json(&wiring, &registry, RoomShape::OneOf);
    // `Today` does no work at all: it is the cached set, rendered as it always was. This is the
    // statement that the pin above still holds for every door that never heard of the shape.
    assert_eq!(
        today,
        wiring.tools_json(&letibot_tools::head::schemas()),
        "a door that says nothing gets the head exactly as it was"
    );
    assert_eq!(
        today.len(),
        oneof.len(),
        "the same tools, in the same order"
    );
    let moved: Vec<usize> = (0..today.len())
        .filter(|i| today[*i] != oneof[*i])
        .collect();
    assert_eq!(
        moved.len(),
        1,
        "one entry of {} differs: {moved:?}",
        today.len()
    );
    let room = &oneof[moved[0]];
    assert!(
        room.contains("\"room\""),
        "the entry that moved is the room tool's: {room}"
    );
    assert!(room.contains("\"oneOf\""), "and it carries the branches");
    assert!(
        !today[moved[0]].contains("\"oneOf\""),
        "the flat head carries none"
    );
    // The A/B measured about 1,900 tokens for this on the darwin tokenizer; a jump far past that is
    // prose in the branches, which is what the tools test pins shut.
    assert!(
        room.len() > today[moved[0]].len(),
        "the branches cost the head something"
    );
    assert!(
        room.len() - today[moved[0]].len() < 12_000,
        "the room entry grew by {} bytes, far past what the shape costs",
        room.len() - today[moved[0]].len()
    );
}

/// Which head a session opens with is the door's word in `providers.toml` and nothing else: the
/// `[provider.NAME]` entry, the `[model."NAME"]` block of one served model over it, and `today` for
/// a door that says nothing — including a session with no door at all, which is the daemon's own
/// server. No code names a model to get there.
#[test]
fn the_room_shape_follows_the_door_and_nothing_else() {
    use letibot_tools::builtins::room::RoomShape;
    let dir = Dir::new("room-shape");
    let providers = dir.path().join("providers.toml");
    let own = "protocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nhosting = \"self\"\n";
    std::fs::write(
        &providers,
        format!(
            "[provider.trial]\n{own}room_schema = \"oneof\"\n\n\
             [provider.silent]\n{own}\n\n\
             [model.\"local.fleet\"]\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nroom_schema = \"oneof\"\n"
        ),
    )
    .expect("a providers file");
    let mut cfg = Config::for_this_box(dir.path());
    cfg.providers_file = Some(providers);
    let seated = |name: &str| {
        let mut c = cfg.clone();
        c.provider = Some(crate::config::ProviderConfig {
            name: name.to_string(),
            ..Default::default()
        });
        crate::harness::open::room_shape(&c)
    };
    assert_eq!(seated("trial"), RoomShape::OneOf, "the door said the word");
    assert_eq!(
        seated("silent"),
        RoomShape::Today,
        "a door that says nothing"
    );
    assert_eq!(
        seated("no-such-door"),
        RoomShape::Today,
        "and a door the file has never heard of"
    );
    assert_eq!(
        seated("local.fleet"),
        RoomShape::OneOf,
        "one served model's own block answers for its name"
    );
    cfg.provider = None;
    assert_eq!(
        crate::harness::open::room_shape(&cfg),
        RoomShape::Today,
        "no door is the daemon's own server, and it is not a door's to guess"
    );
}
