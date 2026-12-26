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
    providers_file: &std::path::Path,
) -> (Harness, Captured) {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = crate::dialect::Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.store = Some(db.to_path_buf());
    cfg.session_id = id.into();
    cfg.session_scratch = Some(scratch.to_path_buf());
    cfg.notes_home = Some(notes_home.to_path_buf());
    cfg.providers_file = Some(providers_file.to_path_buf());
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
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let own = OwnBox::new(
        "stable-order-two",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let a = Dir::new("wt-a");
    let b = Dir::new("wt-b");
    let store = Dir::new("store");
    let db = store.path().join("sessions.db");
    for (dir, scratch, id) in [
        (a.path(), a.path().join("scratch"), "s-order-a"),
        (b.path(), b.path().join("scratch"), "s-order-b"),
    ] {
        std::fs::write(dir.join("AGENTS.md"), big_agents()).unwrap();
        let pnotes = project_notes_for(dir, own.notes());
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
        own.notes(),
        own.providers(),
    );
    let (hb, cb) = open_capturing(
        b.path(),
        &db,
        "s-order-b",
        &b.path().join("scratch"),
        own.notes(),
        own.providers(),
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
    let (head_system, head_tools) = fixed_head();
    assert_eq!(
        ha.prefix.system, head_system,
        "the shared prefix is the build's one fixed head"
    );
    assert_eq!(
        ha.prefix.tools_json, head_tools,
        "the head tools are the build's fixed head::schemas set"
    );
    assert_eq!(
        hb.prefix.system, head_system,
        "the second worktree carries the same head"
    );
    assert_eq!(
        hb.prefix.tools_json, head_tools,
        "the second worktree carries the same head tools"
    );
    assert!(
        ha.late_system().contains("### AGENTS.md"),
        "the AGENTS index is in the late tier, keyed by the repository-relative path: {}",
        &ha.late_system()[..ha.late_system().len().min(400)]
    );
    assert!(
        !ha.late_system()
            .contains(&a.path().join("AGENTS.md").display().to_string()),
        "the AGENTS entry is keyed repository-relative, not by the worktree path"
    );
    assert!(
        !ha.prefix.system.contains("### AGENTS.md"),
        "the project's instruction index is not in the head"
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
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let own = OwnBox::new(
        "stable-order-note",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let ws = Dir::new("ws-note");
    let store = Dir::new("store-note");
    let db = store.path().join("sessions.db");
    std::fs::write(ws.path().join("AGENTS.md"), big_agents()).unwrap();
    let pnotes = project_notes_for(ws.path(), own.notes());
    std::fs::create_dir_all(&pnotes).unwrap();
    std::fs::write(pnotes.join("note-one.md"), "# One\n\nfirst note.\n").unwrap();

    let (h1, c1) = open_capturing(
        ws.path(),
        &db,
        "s-note-one",
        &ws.path().join("scratch-1"),
        own.notes(),
        own.providers(),
    );
    std::fs::write(pnotes.join("note-two.md"), "# Two\n\nsecond note.\n").unwrap();
    let (h2, c2) = open_capturing(
        ws.path(),
        &db,
        "s-note-two",
        &ws.path().join("scratch-2"),
        own.notes(),
        own.providers(),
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

fn quiet_session(
    workspace: &std::path::Path,
    db: &std::path::Path,
    id: &str,
    scratch: &std::path::Path,
    notes_home: &std::path::Path,
    providers: &std::path::Path,
) -> Harness {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = crate::dialect::Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.store = Some(db.to_path_buf());
    cfg.session_id = id.into();
    cfg.session_scratch = Some(scratch.to_path_buf());
    cfg.notes_home = Some(notes_home.to_path_buf());
    cfg.seat = crate::config::Seat::Leticode;
    cfg.allow_bash = true;
    cfg.web_search = None;
    cfg.web_fetch = false;
    cfg.providers_file = Some(providers.to_path_buf());
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    Harness::open(&parts, cfg, hub).expect("the session opens")
}

fn composed_prefix(
    base: &Harness,
    facts: &crate::config::SeatFacts,
    _schemas: &[letibot_tools::ToolSchema],
) -> letibot_dialect::StablePrefix {
    let mut cfg = base.cfg.clone();
    let overlay = cfg.seat_overlay.clone().unwrap_or_default();
    let notes = crate::standing_notes::carried(&base.prefix.system);
    cfg.compose_for_seat_tiers(facts, &overlay, notes, None);
    let wiring = crate::dialect::Dialect::Qwen.wiring(None);
    letibot_dialect::StablePrefix {
        system: cfg.system_shared,
        tools_json: crate::harness::open::head_tools_json(&wiring, &base.runtime.registry),
    }
}

/// The one R602 head: the build's fixed system text and its fixed tool schema set.
fn fixed_head() -> (String, Vec<String>) {
    let wiring = crate::dialect::Dialect::Qwen.wiring(None);
    let mut schemas = letibot_tools::head::schemas();
    let (flowy, _slot) = letibot_flowy::Flowy::unattached();
    schemas.push(letibot_tools::runtime::Tool::head_schema(&flowy));
    (crate::config::head_system(), wiring.tools_json(&schemas))
}

fn rendered(prefix: &letibot_dialect::StablePrefix) -> String {
    let wiring = crate::dialect::Dialect::Qwen.wiring(None);
    let spans = wiring.renderer.render(prefix, &[]);
    letibot_dialect::spans_to_string(&spans)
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

fn measure_capability_pair(
    label: &str,
    a: &letibot_dialect::StablePrefix,
    b: &letibot_dialect::StablePrefix,
    core: &str,
) -> (usize, usize, usize) {
    let mut by_name = std::collections::BTreeMap::new();
    for t in &a.tools_json {
        by_name.insert(tool_name(t), t.clone());
    }
    let core_entries: Vec<String> = crate::dialect::CORE_TOOLS
        .iter()
        .map(|n| {
            by_name
                .get(*n)
                .cloned()
                .unwrap_or_else(|| panic!("{label}: core tool `{n}` is not seated"))
        })
        .collect();
    let core_tools_bytes = core_entries.join("\n").len();
    let sys_common = common_prefix_len(&a.system, &b.system);
    let tools_common = common_prefix_len(&a.tools_json.join("\n"), &b.tools_json.join("\n"));
    let ra = rendered(a);
    let rb = rendered(b);
    let rendered_common = common_prefix_len(&ra, &rb);
    println!(
        "{label}: invariant_core={} system_common={} core_tools={} tools_common={} rendered_common={}",
        core.len(),
        sys_common,
        core_tools_bytes,
        tools_common,
        rendered_common
    );
    (sys_common, tools_common, rendered_common)
}

fn check_capability_pair(
    label: &str,
    a: &letibot_dialect::StablePrefix,
    b: &letibot_dialect::StablePrefix,
    core: &str,
) {
    let names_a: Vec<String> = a.tools_json.iter().map(|t| tool_name(t)).collect();
    let names_b: Vec<String> = b.tools_json.iter().map(|t| tool_name(t)).collect();
    let core_n = crate::dialect::CORE_TOOLS.len();
    let mut by_name = std::collections::BTreeMap::new();
    for t in &a.tools_json {
        by_name.insert(tool_name(t), t.clone());
    }
    let core_entries: Vec<String> = crate::dialect::CORE_TOOLS
        .iter()
        .map(|n| {
            by_name
                .get(*n)
                .cloned()
                .unwrap_or_else(|| panic!("{label}: core tool `{n}` is not seated"))
        })
        .collect();
    let core_tools_bytes = core_entries.join("\n").len();
    let sys_common = common_prefix_len(&a.system, &b.system);
    let tools_common = common_prefix_len(&a.tools_json.join("\n"), &b.tools_json.join("\n"));
    let ra = rendered(a);
    let rb = rendered(b);
    let rendered_common = common_prefix_len(&ra, &rb);
    assert!(
        names_a.len() >= core_n && names_b.len() >= core_n,
        "{label}: too few tools seated"
    );
    assert_eq!(
        &names_a[..core_n],
        crate::dialect::CORE_TOOLS,
        "{label}: core tools are not first in the prompt"
    );
    assert_eq!(
        &names_b[..core_n],
        crate::dialect::CORE_TOOLS,
        "{label}: core tools are not first in the prompt"
    );
    assert_eq!(
        &a.tools_json[..core_n],
        &b.tools_json[..core_n],
        "{label}: core tool bytes differ"
    );
    assert!(
        a.system.starts_with(core) && b.system.starts_with(core),
        "{label}: the invariant core is not the opening"
    );
    assert!(
        sys_common >= core.len(),
        "{label}: system common prefix {sys_common} < invariant core {}",
        core.len()
    );
    assert!(
        tools_common >= core_tools_bytes,
        "{label}: tools common prefix {tools_common} < core tools {core_tools_bytes}"
    );
    assert!(
        rendered_common >= core_tools_bytes,
        "{label}: rendered common prefix {rendered_common} < core tools {core_tools_bytes}"
    );
}

/// Sessions that differ only in a capability (web tools, transcript) or in the box's doors list
/// still share the whole invariant core and every core tool's bytes.
#[test]
fn capability_and_box_differences_keep_the_invariant_core_and_core_tools_shared() {
    // A box of its own, as this file's other tests have: the sessions open a boundary that binds
    // paths under `$HOME`, which a parallel test may move and delete meanwhile.
    let _own = OwnBox::new("cap-box-home", "");
    let ws = Dir::new("cap-ws");
    let store = Dir::new("cap-store");
    let notes = Dir::new("cap-notes");
    let fixtures = Dir::new("cap-box");
    let db = store.path().join("sessions.db");
    let door_a = fixtures.path().join("providers-a.toml");
    let door_b = fixtures.path().join("providers-b.toml");
    let head = "[provider.doora]\nprotocol = \"chat-completions\"\n\
                url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\n\
                model = \"m-door-a\"\nhosting = \"self\"\n";
    std::fs::write(&door_a, head).expect("providers a");
    std::fs::write(
        &door_b,
        format!(
            "{head}\n[provider.doorb]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:10/v1/chat/completions\"\nkey = \"k\"\n\
             model = \"m-door-b\"\nhosting = \"self\"\n"
        ),
    )
    .expect("providers b");
    let base = quiet_session(
        ws.path(),
        &db,
        "s-cap-a",
        &ws.path().join("scratch-a"),
        notes.path(),
        &door_a,
    );
    let other_box = quiet_session(
        ws.path(),
        &db,
        "s-cap-b",
        &ws.path().join("scratch-b"),
        notes.path(),
        &door_b,
    );
    let facts = base.cfg.seat_facts.clone().expect("seat facts at open");
    let schemas = base.runtime.registry.schemas();
    let base_prefix = composed_prefix(&base, &facts, &schemas);
    assert_eq!(
        base_prefix, base.prefix,
        "the fixture composes the prompt the harness opened with"
    );

    let core: String = crate::config::INVARIANT_SECTIONS
        .iter()
        .filter_map(|n| crate::config::default_section(n, &facts))
        .collect::<Vec<_>>()
        .join("\n\n");

    let mut web_facts = facts.clone();
    web_facts.tools.insert("web_search".into());
    web_facts.tools.insert("web_fetch".into());
    let mut web_schemas = schemas.clone();
    web_schemas.push(letibot_tools::Tool::schema(
        &letibot_tools::builtins::external::web::WebSearch::new(Arc::new(
            letibot_tools::builtins::external::web::UnavailableSearch,
        )),
    ));
    web_schemas.push(letibot_tools::Tool::schema(
        &letibot_tools::builtins::external::web::WebFetch::new(Arc::new(
            letibot_tools::builtins::external::web::UnavailableFetcher,
        )),
    ));
    let web_prefix = composed_prefix(&base, &web_facts, &web_schemas);

    let mut no_transcript_facts = facts.clone();
    no_transcript_facts.tools.remove("transcript");
    let no_transcript_schemas: Vec<_> = schemas
        .iter()
        .filter(|s| s.name != "transcript")
        .cloned()
        .collect();
    let no_transcript_prefix = composed_prefix(&base, &no_transcript_facts, &no_transcript_schemas);

    assert_eq!(
        base.prefix.system, other_box.prefix.system,
        "the box's doors no longer shape the head"
    );
    let (head_system, head_tools) = fixed_head();
    for (label, h) in [("base", &base), ("other box", &other_box)] {
        assert_eq!(
            h.prefix.system, head_system,
            "{label}: the fixed head system"
        );
        assert_eq!(
            h.prefix.tools_json, head_tools,
            "{label}: the fixed head tools"
        );
    }
    let other_prefix = composed_prefix(&other_box, &facts, &other_box.runtime.registry.schemas());
    assert_eq!(
        other_prefix, other_box.prefix,
        "the other box composes what it opened with"
    );
    let pairs = [
        ("web tools vs none", &base_prefix, &web_prefix),
        ("transcript vs none", &base_prefix, &no_transcript_prefix),
        ("different doors list", &base_prefix, &other_prefix),
    ];
    for (label, a, b) in pairs {
        measure_capability_pair(label, a, b, &core);
    }
    for (label, a, b) in pairs {
        check_capability_pair(label, a, b, &core);
        assert_eq!(
            a.system, head_system,
            "{label}: a capability difference does not shape the head"
        );
        assert_eq!(
            a.tools_json, head_tools,
            "{label}: the head tools are the fixed head::schemas set"
        );
        assert_eq!(
            a, b,
            "{label}: capability differences no longer split the head"
        );
    }
}
