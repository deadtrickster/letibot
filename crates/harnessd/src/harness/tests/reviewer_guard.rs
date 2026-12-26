//! An unattended reviewer whose guard does not answer is refused, and nobody is asked. The
//! operator: *the guard oracle `qwen-3.8-27b` at `127.0.0.1:8081` "did not answer · 0 ms"*, and
//! the card for it reached their own head. A card is for a seat with a person.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use letibot_sessionlog::event::SubagentAsk;
use letibot_sessionlog::hub::{CommandKind, Hub, Reply};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::registry::Registry;
use letibot_tools::mode::Mode;
use letibot_tools::{Access, GateCall, GateDecision};
use letibot_transcript::ToolOutcome;
use letibot_turn::Endpoint;

use super::*;
use crate::answers::{Answers, HeadAdjudicator, SubagentAdjudicator};
use crate::config::Seat;

const OPERATOR: &str = "s-operator";
const QUEUE: &str = "s-gatekeeper-0123456789ab";
const REVIEWER: &str = "s-gatekeeper-0123456789ab-sub-1";

/// A scratch directory that removes itself.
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

/// A loopback port nothing listens on: a connection to it is refused at once, which is the
/// guard's "did not answer · 0 ms".
fn a_dead_guard() -> Endpoint {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("the address").port();
    drop(listener);
    Endpoint::new("127.0.0.1", port)
}

fn config(id: &str, dir: &Path, seat: Seat, guard: Endpoint) -> Config {
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.seat = seat;
    // A fixture opens on a box with no namespaces: the gatekeeper seat wants a confined backend
    // where there is one, and nothing here asserts a boundary.
    cfg.unconfined = true;
    cfg.allow_bash = true;
    // Automode, the point a reviewer of a project at the default stands at, with the guard.
    cfg.mode = Mode::AUTO;
    cfg.oracle = Some(guard);
    cfg.oracle_model = Some("qwen-3.8-27b".into());
    // The operator's `[gatekeeper]` widens the guard's reach. The built-in narrowest scope stops at
    // the project, a push is outside it, and an oracle is not consulted about what is not its
    // business: the card then reads as the guard's silence without the guard ever being asked.
    let every: Vec<String> = letibot_tools::intent::Intent::ALL
        .iter()
        .map(|i| i.as_str().to_string())
        .collect();
    cfg.oracle_scope = Some(
        letibot_tools::authorise::OracleScope::declared(&every, Some("external"), &["bash".into()])
            .expect("every intent and the widest reach are names this build knows"),
    );
    // A search key on the box seats `web_search`, and the box's permission file is not the
    // fixture's either.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.store = Some(dir.join("sessions.db"));
    cfg
}

/// The call that leaves every place a session owns, so the point's own ladder cannot admit it
/// and the guard is asked.
fn a_push<'a>(args: &'a serde_json::Value, ws: &'a str) -> GateCall<'a> {
    GateCall {
        name: "bash",
        access: Access::Exec,
        args,
        turn_id: "t1",
        call_id: "c1",
        workspace: ws,
        target_exists: None,
        scripts: &[],
        preview: &[],
    }
}

/// The head's side, as `letibot-tui` does it: wait for a card on `hub` and answer it `deny`.
/// `true` when one was there to answer.
fn answerer(
    hub: Arc<Hub>,
    head_id: String,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            if let Some(d) = hub.snapshot().open_decisions.first() {
                hub.submit(
                    &head_id,
                    "c1",
                    0,
                    CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Permission {
                            option_id: "deny".into(),
                            pattern: None,
                            note: None,
                        },
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    })
}

/// The operator's words for the refusal: the guard's id, its endpoint and the fact.
fn assert_the_guards_own_words(tell: &str, guard: &Endpoint) {
    let authority = guard.authority();
    assert!(
        tell.contains(&format!("qwen-3.8-27b at {authority} did not answer")),
        "the refusal names the guard and its endpoint: {tell}"
    );
    assert!(tell.contains(" ms"), "and the fact's timing: {tell}");
    assert!(
        tell.contains("Rewrite it") && tell.contains("ask the operator"),
        "and says what to do: {tell}"
    );
}

/// The operator's own session at automode, the guard dead: its call is put to the person at its
/// head, as it always was. The fixture's other half, and the pin that an attended card is not
/// this change's to move.
#[test]
fn an_attended_sessions_card_for_a_guard_that_does_not_answer_is_unchanged() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    let dir = Scratch::new("reviewer-guard-attended");
    let guard = a_dead_guard();
    let parts = Parts::load(&Config::for_this_box(&dir.0)).expect("the tokeniser loads");
    let cfg = config(OPERATOR, &dir.0, Seat::Leticode, guard.clone());
    let hub = Hub::new(OPERATOR);
    let head = hub.attach("tui", "operator", Caps::default(), 0);
    let h = Harness::open_with(&parts, cfg, hub.clone(), None, None).expect("the session opens");
    let stop = Arc::new(AtomicBool::new(false));
    let head_side = answerer(hub.clone(), head.head_id.clone(), stop.clone());
    let ws = dir.0.display().to_string();
    let ask = std::thread::spawn(move || {
        let args = serde_json::json!({ "command": "git push origin HEAD" });
        h.runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&a_push(&args, &ws))
    });
    // However long the card's own budget is, a person answers it here: the ask returns.
    let d = ask.join().expect("the ask thread");
    stop.store(true, Ordering::SeqCst);
    assert!(
        head_side.join().expect("the head's thread"),
        "no card reached the operator's head for their own session's call"
    );
    assert!(
        matches!(d, GateDecision::Refuse { .. }),
        "the person denied it: {d:?}"
    );
}

/// A reviewer is a child of the review queue's session, seated where nobody sits. Its guard not
/// answering used to be a card on whatever head was attached to any session of the daemon, and
/// the operator's was. It is now the refusal itself, with the guard's own words.
#[test]
fn a_reviewer_whose_guard_does_not_answer_is_refused_and_nobody_is_asked() {
    // The reviewer's boundary binds paths under `$HOME` and `$XDG_CACHE_HOME`.
    let _env = letibot_testenv::EnvGuard::lock();
    let dir = Scratch::new("reviewer-guard-reviewer");
    let guard = a_dead_guard();
    let parts = Parts::load(&Config::for_this_box(&dir.0)).expect("the tokeniser loads");
    let registry = Registry::new();
    // The operator's session and its deciding head: where the card used to land.
    let operator = Hub::new(OPERATOR);
    let answers = Arc::new(Answers::new());
    operator.set_answer_sink(answers.clone());
    let _head = operator.attach("tui", "operator", Caps::default(), 0);
    let mut cfg = config(REVIEWER, &dir.0, Seat::Gatekeeper, guard.clone());
    cfg.parent_session_id = Some(QUEUE.into());
    let at = cfg.store_at().expect("the fixture has a store");
    // The child's adjudicator as the spawn builds it: its asks surface at the tree's root's head.
    let sub = SubagentAdjudicator::new(
        SubagentAsk {
            handle: REVIEWER.into(),
            task: "review agent/x".into(),
            root: OPERATOR.into(),
            ..Default::default()
        },
        Some(HeadAdjudicator::new(operator.clone(), answers.clone())),
    );
    let ws = dir.0.display().to_string();
    let ask = {
        let hub = Hub::new(REVIEWER);
        let h = Harness::open_with_registry(
            &parts,
            cfg,
            hub,
            Some(Box::new(sub)),
            None,
            registry.clone(),
        )
        .expect("the reviewer opens");
        std::thread::spawn(move || {
            let args = serde_json::json!({ "command": "git push origin HEAD" });
            h.runtime
                .gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .admit(&a_push(&args, &ws))
        })
    };
    // A regression puts the call to a person and waits out the card's budget: say so in 20 s.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ask.join());
    });
    let Ok(joined) = rx.recv_timeout(Duration::from_secs(20)) else {
        panic!("the reviewer's call did not come back: it was put to a person");
    };
    let d = joined.expect("the ask thread");
    let tell = match d {
        GateDecision::Refuse {
            outcome: ToolOutcome::Denied { .. },
            tell,
        } => tell,
        other => panic!("not a refusal back to the reviewer: {other:?}"),
    };
    assert_the_guards_own_words(&tell, &guard);
    // And nobody was asked: no card on the operator's head, nothing in the queue's relay lane,
    // and no row on a queue board waiting on the operator.
    assert!(
        operator.snapshot().open_decisions.is_empty(),
        "a card reached the operator's head: {:?}",
        operator.snapshot().open_decisions
    );
    assert!(
        registry
            .pending_asks()
            .ids()
            .iter()
            .all(|id| !id.starts_with("relay-ask:")),
        "the queue's relay lane is not empty"
    );
    let store = at.open_existing().expect("the store opens");
    assert!(
        crate::queue_asks::open_asks(&store, QUEUE).is_empty(),
        "a queue board waits on the operator"
    );
}

/// A box that cannot make a command a cgroup of its own seats no `bash` and refuses a confined
/// seat, so a test that runs a command or opens one needs the tree. Held with the environment
/// still: the boundary binds paths under `$HOME`, which another test may move and delete meanwhile.
fn a_scope_tree() -> Option<letibot_testenv::EnvGuard> {
    let env = letibot_testenv::EnvGuard::lock();
    letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().map(|t| t.prune()).is_ok(),
    )
    .map(|()| env)
}
