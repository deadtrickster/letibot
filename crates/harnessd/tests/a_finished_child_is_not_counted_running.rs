//! A child that has ANSWERED must not be counted as running by its parent.
//!
//! The count is the `[subagents (N running)]` line of the `harness` view (`harnessd::facts`), and
//! the word it reads is the child's row on the PARENT's hub - not the store's `subagent_run` row,
//! which is the one the child settles. Two doors can leave that hub row on a word that is not an
//! ending: a later turn that said no ending at all, and a note that says one field and wipes the
//! rest (the fold, pinned in `crates/sessionlog/src/view.rs`). Every assertion here goes through
//! `facts::still_there`, the rule the count itself uses, so the test cannot hold its own list.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::OnceLock;

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::facts::still_there;
use letibot_harnessd::harness::{ChildTurns, later_turn, waiting_where};
use letibot_harnessd::sessions::TodoNagClock;
use letibot_harnessd::turn_tail::Door;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tools::authorise::Speaker;

mod support;

/// What every round answers: a later turn has to SPEAK for its ending to be a `done` with words.
const ANSWER: &str = "The tests passed, and nothing of mine is left open.";

/// The door every child here runs on, installed once for the process: the provider is reached
/// through `XDG_CONFIG_HOME`, which is process-global, so one stub and one config dir serve every
/// test in this binary - the reason `child_jobs_wake.rs` holds exactly one test.
fn the_stub() -> &'static str {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("letibot-finished-child-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("letibot")).expect("the stub's config dir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port for the stub");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().expect("the stub's address").port()
        );
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let (line, body) = support::stub::read_request(conn.try_clone().expect("a clone"));
                // The daemon's probe of the door is not a round; a 404 ends the watch after one.
                if support::stub::is_probe(&line, &body) {
                    let _ = support::stub::answer_probe(conn);
                    continue;
                }
                if !line.starts_with("POST") {
                    let _ = write_json(conn, "{\"data\":[]}");
                    continue;
                }
                let _ = write_sse(conn, ANSWER);
            }
        });
        std::fs::write(
            dir.join("letibot/providers.toml"),
            format!(
                "# Written by a_finished_child_is_not_counted_running.rs. Nothing here is the \
                 operator's file.\n[deepseek]\nkey = \"sk-test\"\nurl = \"{url}\"\n"
            ),
        )
        .expect("the providers file");
        // SAFETY: every test in this binary asks for the stub before it opens a harness, and both
        // variables name this file's own directory, never the operator's.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            std::env::set_var("XDG_DATA_HOME", &dir);
            std::env::remove_var("DEEPSEEK_API_KEY");
        }
        url
    })
}

fn write_json(mut stream: TcpStream, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

fn write_sse(mut stream: TcpStream, answer: &str) -> std::io::Result<()> {
    let frame = |v: serde_json::Value| format!("data: {v}\n\n");
    let mut body = String::new();
    body.push_str(&frame(
        serde_json::json!({"choices":[{"delta":{"content":answer}}]}),
    ));
    body.push_str(&frame(
        serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
    ));
    body.push_str(&frame(serde_json::json!({"choices":[],"usage":{
        "prompt_tokens": 50,
        "completion_tokens": 9,
    }})));
    body.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// A child whose parent's hub is in the same registry - the shape `later_turn` publishes through -
/// with the clocks its own thread keeps. `with_parent` is the door's world: a parent session the
/// daemon still holds, or one that has gone away.
struct AChild {
    sub: Harness,
    turns: ChildTurns,
    parent: Option<Arc<Hub>>,
}

fn a_child(tag: &str, with_parent: bool) -> AChild {
    let _ = the_stub();
    let dir = std::env::temp_dir().join(format!(
        "letibot-finished-child-{tag}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("the child's workspace");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = Dialect::Qwen;
    cfg.http_retries = 0;
    // The byte vocabulary: this is about the row a parent is told, not about a model file.
    cfg.vocab_gguf = None;
    cfg.context_window = None;
    cfg.store = Some(dir.join("sessions.db"));
    cfg.session_id = "s-child".into();
    cfg.parent_session_id = Some("s-parent".into());
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no model file");
    *parts.mode_store.write().unwrap_or_else(|e| e.into_inner()) =
        letibot_harnessd::modes::ModeStore::default();
    let registry = Registry::new();
    let wiring = || SessionWiring {
        workspace: dir.display().to_string(),
        ..Default::default()
    };
    let parent = with_parent.then(|| {
        let hub: Arc<Hub> = registry.new_hub("s-parent".to_string());
        registry
            .adopt(hub.clone(), "the parent", wiring(), None)
            .expect("the registry holds the parent");
        hub
    });
    let hub: Arc<Hub> = registry.new_hub("s-child".to_string());
    registry
        .adopt(hub.clone(), "the child", wiring(), None)
        .expect("the registry holds the child");
    let sub = Harness::open_with_registry(&parts, cfg, hub, None, None, Arc::clone(&registry))
        .expect("the child opens");
    let turns = ChildTurns::new(&sub, "s-child", TodoNagClock::new());
    AChild { sub, turns, parent }
}

/// Put the parent's row back to the word the hold door leaves it on: the child answered over a job
/// it started, so its row says `held`, which the count reads as work still on the wall.
fn hold_the_row(a: &AChild) {
    let Some(parent) = a.parent.as_ref() else {
        return;
    };
    parent.publish(SessionEvent::Subagent {
        subagent_id: "s-child".into(),
        state: "held".into(),
        prompt: waiting_where(&["j71070".to_string()]),
        role: "coder".into(),
        task: "run the tests and hand off".into(),
        model: "deepseek/deepseek-chat".into(),
        answer: None,
        slug: "the-tests".into(),
    });
    assert!(
        still_there(&the_row(a).state),
        "the shape this test starts from is one the count holds as running"
    );
}

fn the_row(a: &AChild) -> letibot_sessionlog::view::SubagentView {
    a.parent
        .as_ref()
        .expect("this test has a parent hub")
        .snapshot()
        .subagents
        .into_iter()
        .find(|s| s.session_id == "s-child")
        .expect("the child has a row on its parent's hub")
}

/// Every door a child's own thread runs a later turn through says that turn's ENDING on the
/// parent's hub. `a_later_turn_runs` decides which doors say `running` going in - a wake may find
/// nothing to say, and a `running` nothing takes back is worse than none - but the ending is a
/// different question: a turn that ran has one whatever the door announced, and a row left on the
/// word of the turn BEFORE it is read as work still running.
#[test]
fn every_door_that_runs_a_childs_later_turn_says_its_ending() {
    for door in [
        Door::Prompt,
        Door::Message,
        Door::Wake,
        Door::Nag(Some("the board has a row due".into())),
        Door::Census,
        Door::Jobs,
        Door::Limit,
    ] {
        let mut a = a_child(&format!("door-{}", door.word()), true);
        hold_the_row(&a);
        let ran = later_turn(&mut a.sub, &mut a.turns, door.clone(), |h| {
            h.submit_as_a_normal_session(Speaker::Agent, "the job you were waiting on has ended")
                .map(Some)
        });
        assert!(
            matches!(ran, Some(Ok(_))),
            "{}: the door ran no turn, so the test proves nothing",
            door.word()
        );
        let row = the_row(&a);
        assert!(
            !still_there(&row.state),
            "{}: the parent still counts this child running, the row reads `{}`",
            door.word(),
            row.state
        );
        assert_eq!(
            row.answer.as_deref(),
            Some(ANSWER),
            "{}: the turn's own words belong on the row with its ending",
            door.word()
        );
    }
}

/// The door the report was met at, read the way the head reads it: a child parked on a job of its
/// own is woken when that job ends, answers, and its parent's `[subagents (N running)]` line must
/// let it go. The store row already says `done`; the hub row is what the count reads.
#[test]
fn a_child_woken_by_its_own_job_is_not_counted_running_after_answering() {
    let mut a = a_child("wake", true);
    hold_the_row(&a);
    let ran = later_turn(&mut a.sub, &mut a.turns, Door::Wake, |h| {
        h.submit_as_a_normal_session(Speaker::Agent, "the job ended")
            .map(Some)
    });
    assert!(matches!(ran, Some(Ok(_))), "the wake ran a turn");
    let row = the_row(&a);
    assert_eq!(row.state, "done", "the row reads {row:?}");
    assert!(
        !still_there(&row.state),
        "`done` is not a word the count keeps on the wall"
    );
}

/// A child whose parent's hub is gone says NOTHING at all: `say_a_childs_turn` returns where
/// `registry.get(parent)` is `None`, and this is the answer rather than a fallback row - the turn
/// still runs, and there is no hub to invent one on.
#[test]
fn a_child_whose_parent_hub_is_gone_runs_its_turn_and_says_nothing() {
    let mut a = a_child("no-parent", false);
    let ran = later_turn(&mut a.sub, &mut a.turns, Door::Wake, |h| {
        h.submit_as_a_normal_session(Speaker::Agent, "the job ended")
            .map(Some)
    });
    assert!(
        matches!(ran, Some(Ok(reply)) if reply.text == ANSWER),
        "the turn ran and answered, with no parent hub to say it on"
    );
}
