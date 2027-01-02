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

/// The input blocks of every `turn/start` the fake was asked, oldest first: what Codex was told
/// of each turn, with the carry block and the words as the blocks they arrived as.
fn what_codex_was_told(bin: &std::path::Path) -> Vec<Vec<String>> {
    let raw = std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin");
    raw.lines()
        .filter_map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).ok()?;
            (v["method"] == "turn/start").then(|| {
                v["params"]["input"]
                    .as_array()
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|b| b["text"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            })
        })
        .collect()
}

fn words(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn answered(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: vec![],
        truncated: false,
    }
}

fn worked(id: &str, name: &str, args: &str, out: &str) -> [TranscriptItem; 2] {
    [
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.into(),
            }],
            truncated: false,
        },
        TranscriptItem::ToolResult {
            call_id: id.into(),
            name: name.into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: out.into(),
            edits: vec![],
            origin: None,
            media: None,
            blobs: vec![],
            ran_ms: None,
            decision: None,
        },
    ]
}

/// The conversation a session had before it moved onto Codex.
fn a_conversation(h: &mut Harness) {
    let mut rows = vec![
        words("why is the drawer cut off at the bottom?"),
        answered("I'll read the drawer's CSS."),
    ];
    rows.extend(worked(
        "c1",
        "read",
        "{\"path\":\"src/drawer.css\"}",
        "line 40: overflow: hidden",
    ));
    rows.push(answered("The rule at line 40 clips it."));
    h.session
        .append_items(&h.engine, &rows, &mut letibot_turn::events::NullSink)
        .expect("the conversation appends");
}

/// The conversation is on letibot's rows; `/models codex` moves the engine onto a thread that
/// has never seen any of it. The first turn after the switch says it, ahead of the words, once -
/// and the session's record stays the one conversation.
#[test]
fn the_first_codex_turn_after_a_switch_carries_the_conversation_once() {
    let (own, bin) = a_box_with_codex("carry");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    a_conversation(&mut h);

    let moved = h.run_on_codex(Choice::default(), Vec::new());
    assert!(moved.ok, "{:?}", moved.lines);
    assert!(
        moved
            .lines
            .iter()
            .any(|l| l.contains("the conversation so far goes with the first turn")),
        "the switch says what the first turn will do: {:?}",
        moved.lines
    );

    turn(&mut h, "now on codex").expect("the fake answers the turn");
    let told = what_codex_was_told(&bin);
    assert_eq!(told.len(), 1, "one turn/start for one turn: {told:?}");
    let first = &told[0];
    assert!(
        first.len() >= 2,
        "the carry block, then the words: {first:?}"
    );
    assert!(
        first[0].contains("before it switched to Codex"),
        "the block says what it is: {}",
        first[0]
    );
    assert!(
        first[0].contains("operator: why is the drawer cut off at the bottom?"),
        "{}",
        first[0]
    );
    assert!(
        first[0].contains("assistant: I'll read the drawer's CSS."),
        "{}",
        first[0]
    );
    assert!(
        first[0].contains("- called `read` {\"path\":\"src/drawer.css\"} -> ok: line 40"),
        "{}",
        first[0]
    );
    assert_eq!(
        first.last().map(String::as_str),
        Some("now on codex"),
        "this turn's words go after the carried conversation: {first:?}"
    );
    assert!(
        !first[0].contains("now on codex"),
        "what this turn is saying is not carried as what was already said: {}",
        first[0]
    );

    // The second turn says nothing about the past: the thread holds it now.
    turn(&mut h, "and rebuild").expect("the fake answers the turn");
    let told = what_codex_was_told(&bin);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        !told[1].join("\n").contains("before it switched to Codex"),
        "one carry per switch: {:?}",
        told[1]
    );
    // One conversation still: the earlier rows and both answers are on this session.
    assert_eq!(said(&h, "why is the drawer cut off at the bottom?"), 1);
    assert_eq!(said(&h, "FAKE-CODEX-ANSWER"), 2, "{:?}", h.items());
    crate::harness::release_codex("s-codex");
}

/// The switch and the turn are two moments; a daemon restart can land between them. The row is
/// what keeps the promise, and what keeps it once.
#[test]
fn a_restart_between_the_switch_onto_codex_and_its_turn_carries_once() {
    let (own, bin) = a_box_with_codex("carry-restart");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    a_conversation(&mut h);
    let moved = h.run_on_codex(Choice::default(), Vec::new());
    assert!(moved.ok, "{:?}", moved.lines);
    // A turn's worth of rows after the switch, as a switch made at the end of a turn has.
    let rows = [words("the last thing said on letibot")];
    h.session
        .append_items(&h.engine, &rows, &mut letibot_turn::events::NullSink)
        .expect("the rows append");
    h.persist().expect("the conversation persists");
    drop(h);
    crate::harness::release_codex("s-codex");

    let mut h = open(&cfg);
    let restored = h.restore_provider_choice();
    assert_eq!(restored.as_deref(), Some("restored on Codex"));
    turn(&mut h, "where were we").expect("the fake answers the turn");
    let told = what_codex_was_told(&bin);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0][0].contains("operator: why is the drawer cut off at the bottom?"),
        "a restart does not lose the carry: {}",
        told[0][0]
    );
    turn(&mut h, "still there?").expect("the fake answers the turn");
    let told = what_codex_was_told(&bin);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        !told[1].join("\n").contains("before it switched to Codex"),
        "a restart does not earn a second carry: {:?}",
        told[1]
    );
    crate::harness::release_codex("s-codex");
}

/// A letibot round after Codex's rows are on the transcript is built from them: every tool call
/// paired with its result, the thought that produced it beside the call, and no orphan result.
#[test]
fn a_letibot_round_after_codex_pairs_every_call_with_its_result() {
    let (own, _bin) = a_box_with_codex("after-codex");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "run FAKE-CODEX-REASON FAKE-CODEX-TOOL and answer")
        .expect("the fake answers the turn");
    assert!(
        h.items()
            .iter()
            .any(|i| matches!(i, TranscriptItem::Reasoning { text, .. } if text == "FAKE-THOUGHT")),
        "the reasoning row is on the transcript: {:?}",
        h.items()
    );

    // Back to a letibot door: the engine leaves Codex and the rows stay. (A byte-vocabulary
    // fixture cannot take `/models local` - that route needs a GGUF - so the engine moves as the
    // switch would leave it.)
    h.config_mut().engine = Engine::Letibot;
    crate::harness::release_codex("s-codex");

    let door = letibot_provider::testing::delta_door::start();
    h.provider = Some(Box::new(super::rolling::delta_provider(
        &door,
        own.workspace().join("chain.json"),
        true,
        None,
    )));
    h.submit_operator("now answer on letibot")
        .expect("the letibot round answers");

    let posted = door.posted();
    assert_eq!(posted.len(), 1, "{posted:#?}");
    let sent = posted[0].body["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !sent.is_empty(),
        "the round carried the conversation: {:#?}",
        posted[0].body
    );
    let mut open: Option<String> = None;
    let mut saw_call = false;
    let mut saw_result = false;
    let mut saw_thought = false;
    for m in &sent {
        let whole = m.to_string();
        assert!(
            !whole.contains("no result was recorded"),
            "no synthetic answer was needed: {sent:#?}"
        );
        if let Some(calls) = m.get("tool_calls").and_then(|c| c.as_array()) {
            assert!(
                open.is_none(),
                "one call was still open when another opened: {sent:#?}"
            );
            let call = &calls[0];
            let id = call["id"].as_str().expect("a call id").to_string();
            if call["function"]["name"] == "shell" {
                saw_call = true;
                assert!(
                    call["function"]["arguments"]
                        .as_str()
                        .is_some_and(|a| a.contains("FAKE-TOOL-OUTPUT")),
                    "the call's arguments rode the row: {call:#?}"
                );
                assert!(
                    m["reasoning_content"]
                        .as_str()
                        .is_some_and(|r| r.contains("FAKE-THOUGHT")),
                    "the thought that produced the call sits on its assistant: {m:#?}"
                );
                saw_thought = true;
            }
            open = Some(id);
        } else if m["role"] == "tool" {
            let id = m["tool_call_id"].as_str().expect("a tool_call_id");
            assert_eq!(
                open.take().as_deref(),
                Some(id),
                "the tool result answers the call above it: {sent:#?}"
            );
            if m["content"]
                .as_str()
                .is_some_and(|c| c.contains("FAKE-TOOL-OUTPUT"))
            {
                saw_result = true;
            }
        } else {
            assert!(
                open.is_none(),
                "a text row closed the call window without a result: {sent:#?}"
            );
        }
    }
    assert!(
        open.is_none(),
        "the last call was answered before the round: {sent:#?}"
    );
    assert!(saw_call, "the Codex tool call is in the history: {sent:#?}");
    assert!(saw_result, "its result is paired with it: {sent:#?}");
    assert!(
        saw_thought,
        "the reasoning row rode the assistant it belonged to: {sent:#?}"
    );
    crate::harness::release_codex("s-codex");
}

/// Away from Codex and back: the thread it starts has not seen the rows the conversation earned
/// in between, so the first turn on it re-seeds the thread with the conversation so far.
#[test]
fn switching_back_to_codex_re_seeds_the_conversation_it_missed() {
    let (own, bin) = a_box_with_codex("back-again");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "first on codex").expect("the fake answers the turn");
    assert!(
        h.items().iter().any(
            |i| matches!(i, TranscriptItem::Assistant { text, .. } if text == "FAKE-CODEX-ANSWER")
        ),
        "Codex's answer is one of this session's rows: {:?}",
        h.items()
    );

    // Off to a letibot model, which leaves its own answer on the same conversation. (A
    // byte-vocabulary fixture cannot take `/models local` - that route needs a GGUF - so the
    // engine moves as the switch would leave it.)
    h.config_mut().engine = Engine::Letibot;
    crate::harness::release_codex("s-codex");
    h.session
        .append_items(
            &h.engine,
            &[answered("the answer letibot gave in between")],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the letibot answer appends");

    // And back: the thread starts with the conversation it missed, once.
    let back = h.apply_a_models_line("models codex");
    assert!(back.ok, "{:?}", back.lines);
    assert_eq!(h.config().engine, Engine::Codex);
    assert!(
        back.lines
            .iter()
            .any(|l| l.contains("the conversation so far goes with the first turn")),
        "the switch says it re-seeds the thread: {:?}",
        back.lines
    );
    turn(&mut h, "back on codex").expect("the fake answers the turn");
    let told = what_codex_was_told(&bin);
    let last = told.last().expect("the turn was written");
    assert!(
        last[0].contains("assistant: FAKE-CODEX-ANSWER"),
        "the re-seed carries what Codex itself said: {}",
        last[0]
    );
    assert!(
        last[0].contains("assistant: the answer letibot gave in between"),
        "and what letibot said while Codex was away: {}",
        last[0]
    );
    crate::harness::release_codex("s-codex");
}

/// The picker's `codex/<model>` rows come from the app-server's own `model/list`, asked over
/// the connection the session already holds: after one Codex turn the model row offers the
/// catalogue's models, the default marked in its facts.
#[test]
fn a_codex_turn_fills_the_pickers_codex_models_from_its_own_model_list() {
    let (own, bin) = a_box_with_codex("catalogue");
    let cfg = a_cfg(&own);
    let mut h = open(&cfg);
    let _ = h.run_on_codex(Choice::default(), Vec::new());
    turn(&mut h, "hi").expect("the fake answers the turn");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin");
    assert!(
        stdin.contains(r#""method":"model/list""#),
        "the session's own app-server was asked for the catalogue: {stdin}"
    );
    let rows = h.config().settings("", false, &[]);
    let model = rows.iter().find(|r| r.key == "model").expect("a model row");
    let at = model
        .choices
        .iter()
        .position(|c| c == "codex/gpt-6.3-astra")
        .unwrap_or_else(|| {
            panic!(
                "the catalogue's models join the picker: {:?}",
                model.choices
            )
        });
    let facts = rows
        .iter()
        .find(|r| r.key == letibot_sessionlog::protocol::MODEL_FACTS_KEY)
        .expect("a facts row");
    assert!(
        facts.choices[at].starts_with(crate::codex_engine::FACTS)
            && facts.choices[at].contains("default"),
        "the default model is marked beside its row: {:?}",
        facts.choices[at]
    );
    assert!(
        model.choices.iter().any(|c| c == "codex/gpt-6.2-sol"),
        "every model the catalogue names is offered: {:?}",
        model.choices
    );
    crate::codex_engine::forget_catalogue();
    crate::harness::release_codex("s-codex");
}
