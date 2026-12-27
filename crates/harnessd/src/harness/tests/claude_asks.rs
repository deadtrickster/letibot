//! A `can_use_tool` the fake `claude -p` raises during a turn: the card is this session's, it says
//! whose ask it is, an answer on it reaches Claude Code, and an ask Claude Code takes back is taken
//! down at once and never answered.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Engine;
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::event::SubagentAsk;
use letibot_sessionlog::hub::{CommandKind, Reply as Answer};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::view::OpenDecision;
use letibot_tools::mode::Mode;

type Hub = std::sync::Arc<letibot_sessionlog::Hub>;

/// A session of its own on the Claude engine, in a box whose first `claude` on PATH is the fake. The
/// fake logs every line it is written beside itself, which is what "what Claude Code was told" is
/// read from.
fn a_seat(tag: &str) -> (OwnBox, std::path::PathBuf, Config) {
    a_seat_with(tag, |_| {})
}

/// The same, after `env` has set what the daemon's environment holds for the turn.
fn a_seat_with(
    tag: &str,
    env: impl FnOnce(&mut letibot_testenv::EnvGuard),
) -> (OwnBox, std::path::PathBuf, Config) {
    let (mut own, bin) = a_box_with_claude(tag);
    env(own.env());
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.session_id = format!("s-asks-{tag}");
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    cfg.engine = Engine::Claude;
    (own, bin, cfg)
}

/// The session open on the engine, with its hub: where a card lands and where it is answered.
fn open(cfg: &Config) -> (Harness, Hub) {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    let hub: Hub = letibot_sessionlog::Hub::new(&cfg.session_id);
    let h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");
    (h, hub)
}

fn deciding() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

/// Say the words; the fake answers one turn.
fn turn(h: &mut Harness, words: &str) -> Reply {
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
    h.claude_rounds().expect("the fake answers the turn")
}

fn said(hub: &Hub) -> Vec<SessionEvent> {
    hub.retained().into_iter().map(|e| e.event).collect()
}

fn written(bin: &std::path::Path) -> String {
    std::fs::read_to_string(bin.join("stdin")).unwrap_or_default()
}

/// A head that answers the first card whose id starts with `prefix`, as soon as it is open, and
/// hands back the card it answered.
fn answer_when_open(
    hub: Hub,
    head: String,
    prefix: &'static str,
    answer: Answer,
) -> std::thread::JoinHandle<Option<OpenDecision>> {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(card) = hub
                .snapshot()
                .open_decisions
                .iter()
                .find(|d| d.req_id.starts_with(prefix))
                .cloned()
            {
                hub.submit(
                    &head,
                    "c1",
                    0,
                    CommandKind::Answer {
                        req_id: card.req_id.clone(),
                        reply: answer,
                    },
                );
                return Some(card);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no card `{prefix}` was posed"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    })
}

/// Claude Code takes an ask back (`control_cancel_request`, after an interrupt or a subagent stop):
/// its card comes down at once, saying so, and nothing is ever answered for it.
#[test]
fn an_ask_claude_code_takes_back_comes_down_at_once_and_is_never_answered() {
    let (_own, bin, cfg) = a_seat("cancel");
    let (mut h, hub) = open(&cfg);
    let reply = turn(&mut h, "FAKE-ASK+CANCEL");
    assert_eq!(reply.text, "FAKE-CLAUDE-ANSWER");
    let log = said(&hub);
    // The user line is the second one the fake reads, after the handshake: so the ask is its
    // second, and nothing else is asked about.
    assert!(
        log.iter().any(
            |e| matches!(e, SessionEvent::DecisionRequested { req_id, .. } if req_id == "cc-req-fake2")
        ),
        "the card went up: {log:?}"
    );
    let closed = log.iter().find_map(|e| match e {
        SessionEvent::DecisionAnswered { req_id, basis, .. } if req_id == "cc-req-fake2" => {
            Some(basis.clone())
        }
        _ => None,
    });
    assert_eq!(
        closed.as_deref(),
        Some("Claude Code withdrew the ask"),
        "taken down by the withdrawal, not by the turn's end: {log:?}"
    );
    assert!(hub.snapshot().open_decisions.is_empty());
    let stdin = written(&bin);
    assert!(
        !stdin.contains("req-fake2"),
        "nothing is written for a withdrawn ask: {stdin}"
    );
}

/// An ask from one of Claude Code's own subagents is that subagent's card, named by `agent_id` and
/// titled as the CLI titled it; the card says why Claude Code asked; and a head's answer reaches
/// Claude Code as the `control_response` for that request, after which the held turn goes on.
#[test]
fn a_subagents_ask_is_its_card_and_the_answer_reaches_claude_code() {
    let (_own, bin, cfg) = a_seat("agent");
    let (mut h, hub) = open(&cfg);
    let head = hub.attach("tui", "operator", deciding(), 0).head_id;
    let answerer = answer_when_open(
        hub.clone(),
        head,
        "cc-req-fake",
        Answer::Permission {
            option_id: "allow_once".into(),
            pattern: None,
            note: None,
            bounded: false,
        },
    );
    let reply = turn(&mut h, "FAKE-ASK+HOLD+AGENT");
    assert_eq!(reply.text, "FAKE-CLAUDE-ANSWER");
    let card = answerer
        .join()
        .expect("the answerer")
        .expect("the card was posed and answered");
    let SubagentAsk {
        handle,
        task,
        root,
        role,
    } = card.subagent.expect("the subagent's card");
    assert_eq!(handle, "agent-fake");
    assert_eq!(task, "The fake ask");
    assert_eq!(root, cfg.session_id, "posted to this session");
    assert_eq!(role, "");
    assert_eq!(card.target, "echo FAKE-ASKED");
    assert!(card.detail.contains("The fake ask"), "{}", card.detail);
    assert!(
        card.detail
            .contains("Claude Code asked because: subcommandResults"),
        "{}",
        card.detail
    );
    let stdin = written(&bin);
    assert!(
        stdin.contains(
            r#""request_id":"req-fake2","response":{"behavior":"allow","updatedInput":{"command":"echo FAKE-ASKED"}}"#
        ),
        "the answer as Claude Code takes it: {stdin}"
    );
    assert!(
        hub.snapshot().open_decisions.is_empty(),
        "an answered card is closed"
    );
}

/// A process that dies under the turn fails it with its last stderr lines in the sentence (a bad
/// flag, a lost login: the real CLI says them nowhere else), without any line shaped like a key,
/// and the same words are said on the session.
#[test]
fn a_process_that_dies_under_the_turn_fails_it_with_what_it_said_on_stderr() {
    let (_own, _bin, cfg) = a_seat("die");
    let (mut h, hub) = open(&cfg);
    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "FAKE-DIE".into(),
                }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    let err = h.claude_rounds().expect_err("the fake died under the turn");
    let failure = err.to_string();
    assert!(
        failure.contains("`claude -p` exited in the middle of the turn"),
        "{failure}"
    );
    assert!(
        failure.contains("Error: unknown option '--fake-die'"),
        "{failure}"
    );
    assert!(!failure.contains("sk-ant"), "no key-shaped line: {failure}");
    let warned = said(&hub).into_iter().find_map(|e| match e {
        SessionEvent::Warning { code, detail, .. } if code == "claude_exit" => Some(detail),
        _ => None,
    });
    assert_eq!(warned.as_deref(), Some(failure.as_str()));
}

/// A billing variable in the daemon's own environment never reaches the child: what `Proc::spawn`
/// hands the CLI is the daemon's environment through `child_env`. The fake says whether it saw
/// each one, never a value.
#[test]
fn a_billing_variable_in_the_daemons_environment_never_reaches_the_child() {
    let (_own, bin, cfg) = a_seat_with("billing", |env| {
        env.set("ANTHROPIC_API_KEY", "sk-fake-not-a-key");
        env.set("CLAUDE_CODE_USE_BEDROCK", "1");
    });
    let (mut h, _hub) = open(&cfg);
    let reply = turn(&mut h, "say hi");
    assert_eq!(reply.text, "FAKE-CLAUDE-ANSWER");
    let env = std::fs::read_to_string(bin.join("env")).expect("the fake logs what it saw");
    assert!(env.contains("ANTHROPIC_API_KEY=unset\n"), "{env}");
    assert!(!env.contains("=set\n"), "none of them: {env}");
    let home = std::env::var("HOME").expect("the box sets HOME");
    assert!(
        env.contains(&format!("HOME={home}\n")),
        "everything else is inherited: {env}"
    );
}

/// A request the CLI is waiting to send again is said live: a limit is the typed provider trouble
/// with its reset, so a waiter sleeps on it instead of reading a hung session.
#[test]
fn a_retry_that_waits_out_a_limit_is_said_live_with_its_reset() {
    let (_own, _bin, cfg) = a_seat("retry");
    let (mut h, hub) = open(&cfg);
    let reply = turn(&mut h, "FAKE-RETRY");
    assert_eq!(reply.text, "FAKE-CLAUDE-ANSWER");
    let log = said(&hub);
    let trouble = log.iter().find_map(|e| match e {
        SessionEvent::ProviderTrouble {
            kind,
            detail,
            reset_ms,
            count,
            ..
        } => Some((kind.clone(), detail.clone(), *reset_ms, *count)),
        _ => None,
    });
    let Some((kind, detail, reset, count)) = trouble else {
        panic!("the retry was said as trouble: {log:?}")
    };
    assert_eq!(kind, "rate_limit");
    assert_eq!(detail, "seven_day limit");
    assert_eq!(count, 1);
    let reset = reset.expect("the CLI said when it lifts");
    let now = letibot_sessionlog::event::now_ms();
    assert!(
        reset > now && reset <= now + 3_600_000,
        "an hour out, in millis: {reset} against {now}"
    );
    let warned: Vec<String> = log
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Warning { code, detail, .. } if code == "claude_retry" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(
        warned[0].contains("rate_limit") && warned[0].contains("waiting out the seven_day limit"),
        "{}",
        warned[0]
    );
}

/// A child runs in letibot's config directory on letibot's projection: the operator's settings are
/// no source of it, the login is named where it is, the project's instructions are handed over, and
/// the transcript it leaves is found by its id at the next start.
#[test]
fn a_child_runs_in_letibots_config_directory_and_resumes_from_it() {
    let (own, bin, cfg) = a_seat("home");
    std::fs::write(
        own.workspace().join("AGENTS.md"),
        "PROJECT-RULE: be brief\n",
    )
    .expect("the project's instructions");
    let home = own.workspace().join("data/letibot/claude-home");
    let files = home.join("letibot").join(&cfg.session_id);

    let (mut h, _hub) = open(&cfg);
    turn(&mut h, "FAKE-TRANSCRIPT");
    let env = std::fs::read_to_string(bin.join("env")).expect("the fake logs what it saw");
    for want in [
        format!("CLAUDE_CONFIG_DIR={}\n", home.display()),
        format!(
            "CLAUDE_SECURESTORAGE_CONFIG_DIR={}\n",
            own.workspace().join("home/.claude").display()
        ),
    ] {
        assert!(env.contains(&want), "no `{want}` in {env}");
    }
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude ran");
    for want in [
        "--setting-sources user".to_string(),
        "--strict-mcp-config".to_string(),
        format!("--mcp-config {}", files.join("mcp.json").display()),
    ] {
        assert!(argv.contains(&want), "no `{want}` in {argv}");
    }
    let told = std::fs::read_to_string(files.join("instructions.md")).expect("the instructions");
    assert!(told.contains("PROJECT-RULE: be brief"), "{told}");
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);
    assert!(!files.exists(), "the session's files go with its process");

    let (mut h, _hub) = open(&cfg);
    turn(&mut h, "still there?");
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude ran");
    let id = crate::claude_engine::claude_id(&cfg.session_id);
    let last = argv.lines().last().expect("a second start");
    assert!(last.contains(&format!("--resume {id} ")), "{argv}");
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);
    drop(own);
}

fn allow_once() -> Answer {
    Answer::Permission {
        option_id: "allow_once".into(),
        pattern: None,
        note: None,
        bounded: false,
    }
}

/// A session with no head of its own (a queue seat's) hands its permission to the daemon's main
/// session, as any engine's does: the operator answers it there, and it closes on both.
#[test]
fn a_permission_with_no_head_here_is_answered_from_the_main_session() {
    let (_own, bin, cfg) = a_seat("escalated");
    let (mut h, hub) = open(&cfg);
    let main = letibot_sessionlog::Hub::new("s-main");
    let head = main.attach("tui", "operator", deciding(), 0).head_id;
    let set = letibot_sessionlog::pending_asks::PendingAsks::new();
    set.set_main(&main);
    hub.set_escalation(set.clone());
    let answerer = answer_when_open(main.clone(), head, "cc-req-fake", allow_once());
    assert_eq!(turn(&mut h, "FAKE-ASK+HOLD").text, "FAKE-CLAUDE-ANSWER");
    let card = answerer
        .join()
        .expect("the answerer")
        .expect("the main session's head was shown the card");
    let who = card.subagent.expect("the card says whose ask it is");
    assert_eq!(who.handle, cfg.session_id);
    assert_eq!(who.root, "s-main");
    assert!(written(&bin).contains(r#""request_id":"req-fake2","response":{"behavior":"allow""#));
    assert!(hub.snapshot().open_decisions.is_empty());
    assert!(main.snapshot().open_decisions.is_empty());
    assert!(set.ids().is_empty(), "nothing is left pending");
}

/// With nobody anywhere when it was raised, the card waits, and a head that attaches to a sibling
/// session of the daemon is offered it.
#[test]
fn a_permission_waiting_with_no_head_reaches_one_that_attaches_to_a_sibling() {
    let (_own, bin, cfg) = a_seat("sibling");
    let (mut h, hub) = open(&cfg);
    let sibling = letibot_sessionlog::Hub::new("s-sibling");
    let hubs: letibot_sessionlog::hub::Peers = Default::default();
    for h in [&hub, &sibling] {
        h.share_peers(hubs.clone());
        hubs.lock()
            .expect("the peers")
            .push(std::sync::Arc::downgrade(h));
    }
    let person = {
        let (hub, sibling) = (hub.clone(), sibling.clone());
        std::thread::spawn(move || {
            assert!(
                crate::testing::wait_until(crate::testing::PATIENCE, || {
                    !hub.snapshot().open_decisions.is_empty()
                }),
                "the card waits on the session's own hub"
            );
            let head = sibling.attach("tui", "operator", deciding(), 0).head_id;
            answer_when_open(sibling, head, "cc-req-fake", allow_once())
                .join()
                .expect("the sibling's head was shown the card")
        })
    };
    assert_eq!(turn(&mut h, "FAKE-ASK+HOLD").text, "FAKE-CLAUDE-ANSWER");
    person.join().expect("the person");
    assert!(written(&bin).contains(r#""request_id":"req-fake2","response":{"behavior":"allow""#));
    assert!(hub.snapshot().open_decisions.is_empty());
    assert!(sibling.snapshot().open_decisions.is_empty());
}

/// A turn that ends with its ask open takes the card off the session it was relayed to as well.
#[test]
fn a_turn_that_ends_takes_its_card_off_the_main_session() {
    let (_own, _bin, cfg) = a_seat("ended");
    let (mut h, hub) = open(&cfg);
    let main = letibot_sessionlog::Hub::new("s-main");
    let set = letibot_sessionlog::pending_asks::PendingAsks::new();
    set.set_main(&main);
    hub.set_escalation(set.clone());
    turn(&mut h, "FAKE-ASK");
    assert!(
        said(&main)
            .iter()
            .any(|e| matches!(e, SessionEvent::DecisionRequested { .. })),
        "it went up there"
    );
    assert!(main.snapshot().open_decisions.is_empty());
    assert!(set.ids().is_empty());
}
