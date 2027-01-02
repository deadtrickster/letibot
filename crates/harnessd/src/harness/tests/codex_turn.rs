//! A turn under the Codex engine, end to end against the fixture's fake app-server: the words
//! go out as a `turn/start`, the rows land in this session's transcript as they arrive, the
//! thread id is stored before anything can lose it, and a new process resumes that thread. The
//! fake logs beside itself, so `CODEX_HOME`, the stripped billing variables and the argv are
//! all read from the fixture's own tree - never the operator's `~/.codex`.

use super::*;
use crate::claude_engine::Engine;
use crate::codex_engine::Choice;
use letibot_tools::mode::Mode;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/codex_engine/fixtures/fake-codex-app-server"
);

/// The thread id the fake names for every thread it starts.
const THREAD: &str = "019c1f5e-0000-7000-8000-000000000f4c";

/// The fixture's box, with the fake as the first `codex` on PATH. The fake logs beside itself.
fn a_box_with_codex(tag: &str) -> (OwnBox, std::path::PathBuf) {
    let mut own = OwnBox::new(tag, "");
    let bin = own.workspace().join("bin");
    std::fs::create_dir_all(&bin).expect("the fake's directory");
    // Through the install guard, never `fs::copy`: the harness spawns this file by name, and a
    // fork another test thread made while the copy held it open keeps the write descriptor until
    // its own exec, so that spawn answers `ETXTBSY` for as long as the fork waits for a core.
    letibot_tools::testing::copy_exec(&bin.join("codex"), std::path::Path::new(FAKE));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(&path));
    own.env().set(
        "PATH",
        std::env::join_paths(dirs).expect("a PATH from the fixture's directories"),
    );
    (own, bin)
}

fn a_cfg(own: &OwnBox) -> Config {
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.session_id = "s-codex".into();
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    // The shared home, pointed at the fixture: a test never writes the operator's `~/.codex`.
    cfg.codex_home = Some(own.workspace().join("codex-home"));
    cfg
}

fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    Harness::open(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
    )
    .expect("the session opens")
}

fn said(h: &Harness, text: &str) -> usize {
    h.items()
        .iter()
        .filter(|i| match i {
            TranscriptItem::User { parts, .. } => parts
                .iter()
                .any(|p| matches!(p, UserPart::Text { text: t } if t.contains(text))),
            TranscriptItem::Assistant { text: t, .. } => t.contains(text),
            TranscriptItem::ToolResult { payload, .. } => payload.contains(text),
            _ => false,
        })
        .count()
}

fn turn(h: &mut Harness, words: &str) -> Result<Reply, HarnessError> {
    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text { text: words.into() }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    h.codex_rounds()
}

#[test]
fn a_codex_turn_rounds_once_and_lands_every_row_while_it_streams() {
    let (mut own, bin) = a_box_with_codex("turn");
    // The daemon's own key, if a live one were here, must not ride into the child.
    own.env().set("OPENAI_API_KEY", "sk-must-not-pass");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let moved = h.run_on_codex(Choice::default(), Vec::new());
    assert!(moved.ok, "the session moves onto Codex: {:?}", moved.lines);
    assert_eq!(h.config().engine, Engine::Codex);
    let out = turn(&mut h, "run FAKE-CODEX-TOOL and answer").expect("the fake answers the turn");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    assert_eq!(out.rounds, 1);
    assert_eq!(out.tool_calls, 1);
    // The answer row and the tool's rows are in the transcript, paired by the item id.
    assert_eq!(said(&h, "FAKE-CODEX-ANSWER"), 1, "{:?}", h.items());
    assert_eq!(said(&h, "FAKE-TOOL-OUTPUT"), 1, "{:?}", h.items());
    let calls = h
        .items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls.as_slice()),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();
    assert!(calls.iter().any(|c| c.name == "shell"), "{calls:?}");
    // The process it ran: the stdio transport, the fixture's own home, no billing key.
    let argv = std::fs::read_to_string(bin.join("argv")).expect("codex ran");
    assert_eq!(argv.trim(), "app-server --listen stdio://");
    let env = std::fs::read_to_string(bin.join("env")).expect("the fake logged its env");
    assert!(
        env.contains(&format!(
            "CODEX_HOME={}",
            own.workspace().join("codex-home").display()
        )),
        "{env}"
    );
    assert!(env.contains("OPENAI_API_KEY=unset"), "{env}");
    // The thread Codex named is stored the moment it exists, and the window is Codex's own.
    let store = Store::open(cfg.store.as_ref().unwrap()).expect("the store");
    assert_eq!(
        store.provider_choice("s-codex").expect("a choice read"),
        Some(format!("codex#{THREAD}"))
    );
    assert_eq!(
        store
            .session("s-codex")
            .expect("the session row read")
            .expect("the session row")
            .context_window,
        Some(272_000),
        "the window Codex reported, not letibot's"
    );
    crate::harness::release_codex("s-codex");
}

#[test]
fn a_failed_codex_turn_fails_the_turn_with_codexs_own_message() {
    let (own, _bin) = a_box_with_codex("fail");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let err = turn(&mut h, "FAKE-CODEX-FAIL").expect_err("the turn fails as Codex said");
    let words = err.to_string();
    assert!(words.contains("FAKE-CODEX-FAILED"), "{words}");
    // What the turn said before it failed stays: it is the record of a turn that ran.
    assert_eq!(said(&h, "FAKE-CODEX-ANSWER"), 1, "{:?}", h.items());
    crate::harness::release_codex("s-codex");
}

#[test]
fn an_approval_under_allow_all_is_admitted_and_the_turn_goes_on() {
    let (own, bin) = a_box_with_codex("ask");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let out = turn(&mut h, "FAKE-CODEX-ASK then answer")
        .expect("the turn goes on after the approval is admitted");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was asked");
    assert!(
        stdin.contains(r#""decision":"approved""#),
        "the approval went back admitted: {stdin}"
    );
    assert!(
        !stdin.contains("no approval cards for Codex yet"),
        "the ask was not auto-declined: {stdin}"
    );
    assert!(
        h.hub.snapshot().open_decisions.is_empty(),
        "allow-all raised no card: {:?}",
        h.hub.snapshot().open_decisions
    );
    crate::harness::release_codex("s-codex");
}

/// A person at the gate who refuses every call with a fixed reason.
struct RefuseWith(&'static str);

impl letibot_tools::adjudicate::Adjudicator for RefuseWith {
    fn decide(
        &self,
        req: &letibot_tools::adjudicate::AdjudicationRequest,
    ) -> letibot_tools::adjudicate::AdjudicationDecision {
        let id = if req.options.iter().any(|o| o.id == "deny_and_tell") {
            "deny_and_tell"
        } else if req.options.iter().any(|o| o.id == "deny") {
            "deny"
        } else {
            "reject_once"
        };
        letibot_tools::adjudicate::AdjudicationDecision::selected(req, id, "human:test", self.0)
    }

    fn describe(&self) -> String {
        "asked at the head: a test".into()
    }
}

#[test]
fn an_approval_the_gate_refuses_carries_its_reason_back_to_codex() {
    let (own, bin) = a_box_with_codex("ask-deny");
    let mut cfg = a_cfg(&own);
    cfg.session_id = "s-codex-ask-deny".into();
    cfg.mode = Mode::WRITES_ALLOWED;
    cfg.seat = crate::config::Seat::Coder;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open_with(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
        Some(Box::new(RefuseWith("REASON-FOR-CODEX"))),
        None,
    )
    .expect("the session opens");
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let out =
        turn(&mut h, "FAKE-CODEX-ASK then answer").expect("the fake continues after the refusal");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was asked");
    assert!(
        stdin.contains(r#""denied""#),
        "the refusal went back: {stdin}"
    );
    assert!(
        stdin.contains("REASON-FOR-CODEX"),
        "the refusal carries the gate's reason: {stdin}"
    );
    crate::harness::release_codex("s-codex-ask-deny");
}

#[test]
fn a_writes_allowed_session_puts_codexs_approval_on_a_card() {
    let (own, bin) = a_box_with_codex("ask-card");
    let mut cfg = a_cfg(&own);
    cfg.session_id = "s-codex-ask-card".into();
    cfg.mode = Mode::WRITES_ALLOWED;
    cfg.seat = crate::config::Seat::Coder;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    let hub = letibot_sessionlog::Hub::new(&cfg.session_id);
    let caps = letibot_sessionlog::protocol::Caps {
        can_decide: true,
        ..Default::default()
    };
    let head = hub.attach("tui", "operator", caps, 0).head_id;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open_with(&parts, cfg.clone(), hub.clone(), None, None)
        .expect("the session opens");
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let answerer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(card) = hub.snapshot().open_decisions.first().cloned() {
                hub.submit(
                    &head,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: card.req_id,
                        reply: letibot_sessionlog::hub::Reply::Permission {
                            option_id: "allow_once".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return true;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Codex's approval raised no card"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
    let out = turn(&mut h, "FAKE-CODEX-ASK then answer").expect("the card is answered");
    assert!(answerer.join().expect("the answerer thread"));
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was asked");
    assert!(
        stdin.contains(r#""decision":"approved""#),
        "the card's allow went back approved: {stdin}"
    );
    assert!(h.hub.snapshot().open_decisions.is_empty());
    crate::harness::release_codex("s-codex-ask-card");
}

#[test]
fn a_patch_approval_goes_through_the_gate_too() {
    let (own, bin) = a_box_with_codex("patch");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let out = turn(&mut h, "FAKE-CODEX-PATCH then answer")
        .expect("the turn goes on after the patch is admitted");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was asked");
    assert!(
        stdin.contains(r#""decision":"approved""#),
        "the patch went back admitted: {stdin}"
    );
    crate::harness::release_codex("s-codex");
}

#[test]
fn an_mcp_tool_approval_goes_through_the_gate() {
    let (own, bin) = a_box_with_codex("mcp-ask");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let out = turn(&mut h, "FAKE-CODEX-MCP then answer")
        .expect("the turn goes on after the MCP call is admitted");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was asked");
    assert!(
        stdin.contains(r#""action":"accept""#),
        "the MCP tool approval went back accepted: {stdin}"
    );
    crate::harness::release_codex("s-codex");
}

#[test]
fn an_mcp_tool_approval_the_gate_refuses_carries_its_reason() {
    let (own, bin) = a_box_with_codex("mcp-deny");
    let mut cfg = a_cfg(&own);
    cfg.session_id = "s-codex-mcp-deny".into();
    cfg.mode = Mode::WRITES_ALLOWED;
    cfg.seat = crate::config::Seat::Coder;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open_with(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
        Some(Box::new(RefuseWith("MCP-REASON"))),
        None,
    )
    .expect("the session opens");
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    let out =
        turn(&mut h, "FAKE-CODEX-MCP then answer").expect("the fake continues after the refusal");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was asked");
    assert!(
        stdin.contains(r#""action":"decline""#),
        "the MCP tool approval went back declined: {stdin}"
    );
    assert!(
        stdin.contains("MCP-REASON"),
        "the refusal carries the gate's reason: {stdin}"
    );
    crate::harness::release_codex("s-codex-mcp-deny");
}

#[test]
fn the_thread_survives_the_process_a_new_harness_resumes_it_by_id() {
    let (own, bin) = a_box_with_codex("resume");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "the first turn").expect("the fake answers");
    drop(h);
    crate::harness::release_codex("s-codex");
    // The next daemon reads the stored choice and continues the same Codex thread.
    let mut h = open(&cfg);
    let restored = h.restore_provider_choice();
    assert_eq!(restored.as_deref(), Some("restored on Codex"));
    assert_eq!(h.config().engine, Engine::Codex);
    assert_eq!(h.config().codex.thread.as_deref(), Some(THREAD));
    turn(&mut h, "still there?").expect("the second turn answers");
    assert_eq!(said(&h, "the first turn"), 1, "the rows stay");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was told");
    assert!(
        stdin.contains(r#""method":"thread/resume"#)
            && stdin.contains(&format!("\"threadId\":\"{THREAD}\"")),
        "the new process resumed the stored thread: {stdin}"
    );
    crate::harness::release_codex("s-codex");
}

#[test]
fn a_thread_codex_will_not_resume_is_said_and_the_session_keeps_the_name() {
    let (own, bin) = a_box_with_codex("no-resume");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "the first turn").expect("the fake answers");
    drop(h);
    crate::harness::release_codex("s-codex");
    // The fake refuses every resume from here on: the failure names the thread, and the
    // stored name survives so nothing is silently started over.
    std::fs::write(bin.join("resume-fail"), "").expect("the fake refuses resumes");
    let mut h = open(&cfg);
    let _ = h.restore_provider_choice();
    let err = turn(&mut h, "second turn").expect_err("the resume is refused");
    let words = err.to_string();
    assert!(words.contains(THREAD), "{words}");
    let store = Store::open(cfg.store.as_ref().unwrap()).expect("the store");
    assert_eq!(
        store.provider_choice("s-codex").expect("a choice read"),
        Some(format!("codex#{THREAD}")),
        "the refused resume did not overwrite the thread it named"
    );
    crate::harness::release_codex("s-codex");
}

#[test]
fn the_thread_starts_with_the_bridge_named_for_this_seat() {
    let (own, bin) = a_box_with_codex("mcp");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "hi").expect("the fake answers");
    crate::harness::release_codex("s-codex");
    // `thread/start` carried the bridge as dotted config keys, naming this session:
    // the tools behind it speak as this seat, and Codex needs no shared config file.
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin");
    assert!(
        stdin.contains(r#""mcp_servers.leticode.command":"letibot-mcp""#),
        "thread/start carried the bridge: {stdin}"
    );
    assert!(
        stdin.contains(r#""mcp_servers.leticode.env.LETIBOT_ROOM_SESSION":"s-codex""#),
        "the bridge speaks as this seat: {stdin}"
    );
}

#[test]
fn a_worktree_starts_codex_workspace_write_scoped_to_it_and_stays_read_only_without_one() {
    // A linked worktree's `.git` is a file naming the main repository's gitdir.
    let (own, bin) = a_box_with_codex("sandbox-wt");
    let scratch = own.workspace().join("session-scratch");
    std::fs::create_dir_all(&scratch).expect("the session's scratch");
    std::fs::write(own.workspace().join(".git"), "gitdir: /tmp/not-used\n")
        .expect("the worktree marker");
    let mut cfg = a_cfg(&own);
    cfg.session_id = "s-codex-sandbox-wt".into();
    cfg.session_scratch = Some(scratch.clone());
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "hi").expect("the fake answers");
    crate::harness::release_codex("s-codex-sandbox-wt");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin");
    assert!(
        stdin.contains(r#""sandbox":"workspace-write""#),
        "a worktree session runs workspace-write: {stdin}"
    );
    assert!(
        stdin.contains("sandbox_workspace_write.writable_roots"),
        "its writable roots are named: {stdin}"
    );
    assert!(
        stdin.contains(&scratch.display().to_string()),
        "the session's scratch is one of its roots: {stdin}"
    );
    assert!(
        stdin.contains(&own.workspace().display().to_string()),
        "the worktree is one of its roots: {stdin}"
    );
    assert!(
        !stdin.contains(r#""sandbox":"read-only""#),
        "the worktree session is not read-only: {stdin}"
    );

    // A session whose workspace is not a worktree keeps read-only and names no writable roots.
    // The first box's environment guard is dropped first: the lock is not reentrant, so a second
    // `a_box_with_codex` while `own` still lives would wait on this thread's own write lock.
    drop(h);
    drop(own);
    let (own_ro, bin_ro) = a_box_with_codex("sandbox-ro");
    let mut cfg_ro = a_cfg(&own_ro);
    cfg_ro.session_id = "s-codex-sandbox-ro".into();
    let mut h_ro = open(&cfg_ro);
    let _ = h_ro.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h_ro, "hi").expect("the fake answers");
    crate::harness::release_codex("s-codex-sandbox-ro");
    let stdin_ro =
        std::fs::read_to_string(bin_ro.join("stdin")).expect("the fake logged its stdin");
    assert!(
        stdin_ro.contains(r#""sandbox":"read-only""#),
        "no worktree stays read-only: {stdin_ro}"
    );
    assert!(
        !stdin_ro.contains("writable_roots"),
        "read-only names no writable roots: {stdin_ro}"
    );
}

/// Seen 2027-01-02: base64 screenshots landed whole, a megabyte a row, and eleven of them pushed
/// the rest of the conversation out of every window that is bounded in bytes.
#[test]
fn a_codex_commands_output_is_bounded_like_any_tool_row() {
    let (own, _bin) = a_box_with_codex("big");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "run FAKE-CODEX-BIG").expect("the fake answers");
    let payload = h
        .items()
        .iter()
        .find_map(|i| match i {
            TranscriptItem::ToolResult { payload, .. } => Some(payload.clone()),
            _ => None,
        })
        .expect("the command's row");
    let cap = letibot_transcript::stored::cap_for("shell");
    assert!(
        payload.len() <= cap,
        "the row holds {} bytes over the {cap} a stored row may",
        payload.len()
    );
    assert!(payload.starts_with("AAAA"), "the head of the output stays");
    assert!(
        !h.hub
            .warnings()
            .iter()
            .any(|w| w.code == "record_item_pairing"),
        "the bounded row is the one announced: {:?}",
        h.hub.warnings()
    );
    crate::harness::release_codex("s-codex");
}

/// Seen 2027-01-02: Codex prints a crop as base64 to look at it, and the row held the text. The
/// stored row names the picture and carries it as media.
#[test]
fn a_picture_codex_prints_is_stored_as_media_and_not_as_text() {
    let (own, _bin) = a_box_with_codex("picture");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "run FAKE-CODEX-PICTURE").expect("the fake answers");
    let (payload, media) = h
        .items()
        .iter()
        .find_map(|i| match i {
            TranscriptItem::ToolResult { payload, media, .. } => {
                Some((payload.clone(), media.clone()))
            }
            _ => None,
        })
        .expect("the command's row");
    assert_eq!(payload, "PNG 1×1 · 70 B\n");
    let media = media.expect("the picture is on the row");
    assert_eq!(
        (media.mime.as_str(), media.width, media.height),
        ("image/png", Some(1), Some(1))
    );
    assert!(media.has_payload_bytes(), "the picture's bytes were lost");
    crate::harness::release_codex("s-codex");
}

/// Seen 2027-01-02: a Codex head compacted and nothing on the screen said so. Codex folds its own
/// thread, so letibot's rows are all still the record: the notice marks the place, no row goes.
#[test]
fn codex_compacting_its_context_is_said_once_and_keeps_every_row() {
    let (own, _bin) = a_box_with_codex("compact");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "the first turn, FAKE-CODEX-TOOL").expect("the fake answers");
    let before = h.items().to_vec();
    let transcript = h.transcript_id().to_string();
    let compactions = |h: &Harness| {
        h.hub
            .warnings()
            .iter()
            .filter(|w| w.code == "compacted:codex")
            .count()
    };
    assert_eq!(compactions(&h), 0);

    turn(&mut h, "the second turn, FAKE-CODEX-COMPACT").expect("the fake answers");
    assert_eq!(
        compactions(&h),
        1,
        "one compaction is one notice: {:?}",
        h.hub.warnings()
    );
    assert_eq!(h.transcript_id(), transcript, "the transcript was replaced");
    assert_eq!(
        &h.items()[..before.len()],
        &before[..],
        "a row from before the compaction is gone"
    );
    let snap = h.hub.snapshot();
    assert_eq!(snap.items_dropped, 0, "the head's rows were dropped");
    assert!(
        snap.items.iter().any(|r| matches!(
            &r.item,
            Some(TranscriptItem::ToolResult { payload, .. }) if payload.contains("FAKE-TOOL-OUTPUT")
        )),
        "a fresh head is not given the first turn's rows"
    );

    turn(&mut h, "the third turn, FAKE-CODEX-COMPACT").expect("the fake answers");
    assert_eq!(compactions(&h), 2, "a second compaction is a second notice");
    crate::harness::release_codex("s-codex");
}

/// The memory ceiling is arithmetic on the window that bounds the conversation, which for a Codex
/// session is the one Codex reports.
#[test]
fn a_codex_sessions_ceiling_follows_the_window_codex_reports() {
    let (own, _bin) = a_box_with_codex("ceiling");
    let mut cfg = a_cfg(&own);
    cfg.context_window = None;
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    assert_eq!(
        h.footprint().ceiling_bytes,
        crate::footprint::NO_WALL_CEILING
    );
    // Past the floor, so the window is what decides.
    h.codex_window_reported(6_000_000);
    assert_eq!(
        h.footprint().ceiling_bytes,
        crate::footprint::ceiling_for(Some(6_000_000))
    );
}
