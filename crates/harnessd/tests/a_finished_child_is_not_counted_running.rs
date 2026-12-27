//! A child that has ANSWERED must not be counted as running by its parent.
//!
//! The count is the `[subagents (N running)]` line of the `harness` view (`harnessd::facts`), and
//! the word it reads is the child's row on the PARENT's hub - not the store's `subagent_run` row.
//! Two acts can leave that row on a word that is not an ending: a later turn that said no ending,
//! and a note that says one field and wipes the rest (the fold, in `crates/sessionlog/src/view.rs`).
//! Every door that can run a child's later turn is named by `place_of` below; the daemon worker's
//! door is the crate's own and is pinned in `harness::tests::worker_door`.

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

/// The word a prompt carries to make THIS round meet the door's limit. One stub serves every test in
/// this binary, so the refusal is keyed on what the request carries rather than on a counter.
const LIMIT_MARKER: &str = "MEET-THE-PROVIDER-LIMIT";

/// The refusal a metered door answers when its window is spent: a 429 carrying the reset, which is
/// what makes the harness park on the clock instead of working through the retry ladder.
fn write_429(mut stream: TcpStream, secs: u32) -> std::io::Result<()> {
    let body = "{\"error\":{\"message\":\"Usage limit reached for 5 hour. Your limit will reset \
                at 2026-11-07 21:02:27\"}}";
    write!(
        stream,
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {secs}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// The door every child here runs on, installed once for the process: the provider is reached
/// through `XDG_CONFIG_HOME`, which is process-global, so one stub and one config dir serve every
/// test in this binary - the reason `child_jobs_wake.rs` holds exactly one test.
fn the_stub() -> &'static str {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| {
        let dir = letibot_testenv::temp_dir()
            .join(format!("letibot-finished-child-{}", std::process::id()));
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
                if body.contains(LIMIT_MARKER) {
                    let _ = write_429(conn, 3600);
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
    let dir = letibot_testenv::temp_dir().join(format!(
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

/// Where a door runs a child's LATER turn, which is what decides what the parent's row is owed. A
/// child with a thread of its own is served by `serve_child_with`; a PARKED child has none, and the
/// daemon's worker runs its turn, where one door says every ending.
enum Place {
    /// The child's own thread runs this door through `later_turn`, which says its ending.
    OwnThread(&'static str),
    /// Only the worker runs it, and `a_child_turn_ended` says the ending for every worker door at
    /// once: it takes no `Door`, so this half is one row, in `harness::tests::worker_door`.
    Worker(&'static str),
    /// No child is handed this door as a later turn. The sentence says what it is instead.
    Never(&'static str),
}

/// The census: each door of the tail, and where a child's later turn of that door is run. The match
/// is exhaustive on purpose - a new `turn_tail::Door` variant must say which place it holds before
/// this file compiles. A door that reaches a child's later turn by a NEW route belongs here AND in
/// `ALL_DOORS`.
fn place_of(door: &Door) -> Place {
    // `serve_child_with` answers an operator's line at `children.rs:1878` and `:1903` and hears a
    // parent's message at `:1928`; each is `later_turn`, which owes the row its ending.
    match door {
        Door::Prompt => Place::OwnThread("the operator's own line (`children.rs:1878`, `:1903`)"),
        Door::Message => {
            Place::OwnThread("a parent's or peer's message (`children.rs:1905`, `:1928`)")
        }
        // A wake, a plan check and a limit park can find nothing to say; when one does run a turn,
        // the ending belongs to it whatever the door announced going in.
        Door::Wake => Place::OwnThread("the wake its own job rings (`children.rs:1816`)"),
        Door::Nag(_) => Place::OwnThread("the plan check the clock delivers (`children.rs:1840`)"),
        Door::Limit => Place::OwnThread("the park a lifted limit resumes (`children.rs:1773`)"),
        // `Sessions::turn` is the only route these take to a child's session, and it ends the
        // child's turn through `a_child_turn_ended` (`sessions.rs:2990`) whatever the door was.
        Door::Census => Place::Worker(
            "the queue census (`sessions.rs:4164`); a child is never told one, since `Harness::stuck_census` answers `None` but for the project's root (`children.rs:1687`)",
        ),
        Door::OperatorShell => Place::Worker(
            "the operator's `!` line on a session the worker holds (`sessions.rs:4528`)",
        ),
        Door::Reseat => {
            Place::Worker("the reseat the worker runs on a session it holds (`sessions.rs:4839`)")
        }
        // Neither is a child's later turn at all: the first sits inside the FIRST turn, and the
        // second is made by the tail itself and handed to no session.
        Door::Jobs => Place::Never(
            "the turn-back for a job the child started, inside its first turn (`children.rs:1522`, from `run_to_completion` at `:7016`), whose row the spawn's own publish says",
        ),
        Door::Fallback => Place::Never(
            "the continuation `run_turn` makes for itself when a limit lifts (`turn_tail.rs:110`, `:123`), and hands to no session",
        ),
    }
}

/// Every door the tail has, so the rows below walk the whole set instead of a list this file chose.
/// A new variant goes here and into `place_of`, which is the half that fails to compile.
const ALL_DOORS: [Door; 10] = [
    Door::Prompt,
    Door::Message,
    Door::Wake,
    Door::Nag(None),
    Door::Census,
    Door::Jobs,
    Door::OperatorShell,
    Door::Reseat,
    Door::Fallback,
    Door::Limit,
];

/// The census is a census: every door of the tail has a place, the child's own thread holds exactly
/// the five `serve_child_with` drives through `later_turn`, and no row is a bare label.
#[test]
fn the_census_names_every_door_and_where_its_row_is_said() {
    let own: Vec<&str> = ALL_DOORS
        .iter()
        .filter(|door| matches!(place_of(door), Place::OwnThread(_)))
        .map(Door::word)
        .collect();
    assert_eq!(
        own,
        ["prompt", "message", "wake", "nag", "limit"],
        "these are the doors a child's own thread runs a later turn through; a door added to \
         `serve_child_with`, or taken from it, changes this row on purpose"
    );
    for door in ALL_DOORS {
        let said = match place_of(&door) {
            Place::OwnThread(why) | Place::Worker(why) | Place::Never(why) => why,
        };
        assert!(
            !said.is_empty(),
            "{}: a census row that names no door in the tree is not a row",
            door.word()
        );
    }
}

/// A turn that RAN says its ending on the parent's hub, whatever the door announced going in.
/// `a_later_turn_runs` decides which doors say `running` first, and the ending is a different
/// question: a row left on the word of the turn BEFORE this one is read as work still running. The
/// doors come out of `place_of`; the `wake` row is the shape the report was met at.
#[test]
fn every_door_a_childs_own_thread_runs_says_its_ending() {
    for door in ALL_DOORS
        .iter()
        .filter(|door| matches!(place_of(door), Place::OwnThread(_)))
    {
        let why = match place_of(door) {
            Place::OwnThread(why) => why,
            _ => unreachable!("the filter admits only the child's own thread"),
        };
        let mut a = a_child(&format!("door-{}", door.word()), true);
        hold_the_row(&a);
        let ran = later_turn(&mut a.sub, &mut a.turns, door.clone(), |h| {
            h.submit_as_a_normal_session(Speaker::Agent, "the job you were waiting on has ended")
                .map(Some)
        });
        assert!(
            matches!(ran, Some(Ok(_))),
            "{} ({why}): the door ran no turn, so the row it owes is not this test's subject",
            door.word()
        );
        let row = the_row(&a);
        assert_eq!(
            row.state,
            "done",
            "{} ({why}): the row reads {row:?}",
            door.word()
        );
        assert!(
            !still_there(&row.state),
            "{} ({why}): the parent still counts this child running, the row reads `{}`",
            door.word(),
            row.state
        );
        assert_eq!(
            row.answer.as_deref(),
            Some(ANSWER),
            "{} ({why}): the turn's own words belong on the row with its ending",
            door.word()
        );
    }
}

/// The other half of the same rule, green at the base on purpose: a door that ran NO turn has no
/// ending, so nothing takes the row's word back. `a_later_turns_ending` answers `None` rather than
/// invent a word, which is what keeps a wake that found nothing from reading as an answer.
#[test]
fn no_door_says_an_ending_for_a_turn_that_did_not_run() {
    for door in ALL_DOORS {
        let mut a = a_child(&format!("quiet-{}", door.word()), true);
        hold_the_row(&a);
        let ran = later_turn(&mut a.sub, &mut a.turns, door.clone(), |_| Ok(None));
        assert!(
            ran.is_none(),
            "{}: the fixture's door found something to say, so an ending is owed after all",
            door.word()
        );
        let row = the_row(&a);
        assert!(
            still_there(&row.state),
            "{}: a turn that did not run left the row on an ending: `{}`",
            door.word(),
            row.state
        );
        assert!(
            row.answer.is_none(),
            "{}: nothing answered, so the row has no words to keep: {row:?}",
            door.word()
        );
    }
}

/// The route the report was met at, end to end: a child parked on a job of its own is reached by a
/// parent's MESSAGE, runs a later turn, answers - and a note about its model is then said on that
/// same row. The count lets go only if the turn says its ending AND a note carrying one field
/// leaves the rest standing, which is the fold in `crates/sessionlog/src/view.rs`: it replaced the
/// row and put the child back on the wall under its own answer.
#[test]
fn a_parents_message_to_a_parked_child_is_answered_and_a_model_note_keeps_it_answered() {
    let mut a = a_child("parents-message", true);
    hold_the_row(&a);
    // The act the child's loop really makes for a parent's message (`children.rs:1928`), the same
    // door and the same arguments, so this is the report's route and not a stand-in for it.
    let ran = later_turn(&mut a.sub, &mut a.turns, Door::Message, |h| {
        h.parents_message_turn("s-parent", "how far did you get?", Vec::new(), None)
            .map(Some)
    });
    assert!(
        matches!(ran, Some(Ok(_))),
        "the parent's message ran a later turn"
    );
    let row = the_row(&a);
    assert_eq!(
        row.state, "done",
        "the message's turn ended the hold: {row:?}"
    );
    assert_eq!(
        row.answer.as_deref(),
        Some(ANSWER),
        "and said its words on the row"
    );
    // The note `/models` says on the parent's hub, exactly as `tell_its_parent_the_model`
    // (`models.rs:833`): the model and nothing else, every other field empty because an empty
    // field is NOT said.
    a.parent
        .as_ref()
        .expect("a parent hub")
        .publish(SessionEvent::Subagent {
            subagent_id: "s-child".into(),
            state: String::new(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: "deepseek/deepseek-chat".into(),
            answer: None,
            slug: String::new(),
        });
    let row = the_row(&a);
    assert_eq!(
        row.state, "done",
        "a note about the model did not put the child back on the wall: {row:?}"
    );
    assert!(
        !still_there(&row.state),
        "`done` is not a word the count keeps on the wall"
    );
    assert_eq!(
        row.answer.as_deref(),
        Some(ANSWER),
        "the answer the row already had survives a note that says none"
    );
    assert_eq!(
        row.task, "run the tests and hand off",
        "and so does the brief the spawn gave"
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

/// A later turn that ends by PARKING on a provider limit is not a failure. The ending now reaches the
/// parent on every door, so the re-park said `failed` where the spawn's own first turn says it is
/// parked and resumes on its own - and a park is not final: the same turn runs again at the reset.
#[test]
fn a_child_parked_on_a_provider_limit_is_not_reported_as_failed() {
    let mut a = a_child("limit-park", true);
    hold_the_row(&a);
    let ran = later_turn(&mut a.sub, &mut a.turns, Door::Limit, |h| {
        h.submit_as_a_normal_session(Speaker::Agent, &format!("carry on: {LIMIT_MARKER}"))
            .map(Some)
    });
    assert!(
        matches!(ran, Some(Err(_))),
        "the round was refused and the turn parked; the test proves nothing otherwise"
    );
    let row = the_row(&a);
    assert_ne!(row.state, "failed", "a park is not a failure: {row:?}");
    assert_eq!(
        row.state, "running",
        "the word the spawn's park says: {row:?}"
    );
    assert!(
        row.prompt.contains("parked on a provider limit"),
        "and in the spawn's words: {row:?}"
    );
    assert!(
        still_there(&row.state),
        "a parked child is still on the wall: it resumes on its own"
    );
}
