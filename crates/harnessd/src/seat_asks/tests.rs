//! A Claude Code seat's question to the operator reaches the head as an ask, and the answer
//! settles the seat's row where the bridge reads it. And only the operator's head: a daemon whose
//! first session is one of the seat's own children shows nothing (R404).

use letibot_sessionlog::hub::CommandKind;
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::registry::SessionWiring;
use letibot_tokencore::store::{TodoBy, TodoItem, TodoNeed, TodoStatus};

use super::*;
use crate::mergequeue::serve::tests::TempDir;
use crate::{Parts, Sessions};

const MAIN: &str = "s-main";
const SEAT: &str = "cc@stroppy-io";
const CHILD: &str = "s-child";
const QUESTION: &str = "Esc during a `!` run: interrupt it?";

fn wiring() -> SessionWiring {
    SessionWiring {
        model: "m".into(),
        dialect: "d".into(),
        endpoint: "http://127.0.0.1:1".into(),
        workspace: "/w".into(),
    }
}

fn asking(row: &str, question: &str) -> TodoItem {
    TodoItem {
        content: row.into(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs: vec![TodoNeed::Operator {
            question: question.into(),
            options: vec!["go ahead".into(), "hold".into()],
        }],
    }
}

/// One seat with a question on its board, one row that asks nobody anything, and a daemon store.
fn world(tag: &str) -> (TempDir, StoreAt, Arc<Registry>) {
    let dir = TempDir::new(&format!("seat-asks-{tag}"));
    let at = StoreAt::File(dir.0.join("sessions.db"));
    let store = at.open().expect("the store");
    store
        .put_seat_todos(
            SEAT,
            &[
                asking("hand the lab1 hosts to another project", "hand them over?"),
                TodoItem {
                    content: "drain the background jobs".into(),
                    status: TodoStatus::InProgress,
                    by: TodoBy::Model,
                    when: None,
                    needs: Vec::new(),
                },
            ],
        )
        .unwrap();
    store
        .put_seat_todos(
            "cc@quiet",
            &[TodoItem {
                content: "nothing to ask".into(),
                status: TodoStatus::Pending,
                by: TodoBy::Model,
                when: None,
                needs: Vec::new(),
            }],
        )
        .unwrap();
    let registry = Registry::new();
    let hub = registry.new_hub(MAIN.to_string());
    registry
        .adopt(hub, MAIN.to_string(), wiring(), None)
        .expect("adopt");
    (dir, at, registry)
}

fn answer(root: &Arc<Hub>, head: &str, req: &str, option: usize) {
    root.submit(
        head,
        "c1",
        root.head_seq(),
        CommandKind::Answer {
            req_id: req.to_string(),
            reply: Reply::Question(QuestionAnswer {
                option: Some(option),
                note: None,
                free: None,
                abstain: false,
            }),
        },
    );
}

/// The seat's question is a card on the main session - a question, its choices the row's options,
/// naming the seat - and answering it writes the answer on the seat's row.
#[test]
fn a_seats_operator_question_is_a_card_on_the_head_and_its_answer_frees_the_row() {
    let (_dir, at, registry) = world("answer");
    let store = at.open().unwrap();
    let asks = open_asks(&store);
    assert_eq!(asks.len(), 1, "one question, not the quiet seat: {asks:?}");
    assert_eq!(asks[0].seat, SEAT);
    assert_eq!(asks[0].row, "hand the lab1 hosts to another project");

    let root = registry.get(MAIN).unwrap();
    let answered = Answered::default();
    assert_eq!(
        relay(&root, &registry, Some(at.clone()), &asks, &answered),
        1
    );
    let cards = root.snapshot().open_decisions;
    let card = cards
        .iter()
        .find(|c| c.req_id == asks[0].req_id())
        .unwrap_or_else(|| panic!("the seat's question is on the head: {cards:?}"));
    assert_eq!(card.kind, "question");
    assert_eq!(card.summary, "hand them over?");
    assert_eq!(
        card.choices,
        vec!["go ahead".to_string(), "hold".to_string()]
    );
    assert_eq!(
        card.subagent.as_ref().map(|s| s.handle.as_str()),
        Some(SEAT),
        "the card names the seat that asked"
    );
    // The daemon's pending set is what a head attaching later is handed.
    assert!(
        registry
            .pending_asks()
            .pending()
            .iter()
            .any(|p| p.ask == asks[0].req_id()
                && p.kind == letibot_transcript::pending::PendingKind::Question),
        "typed into the pending asks"
    );

    // Another pass posts nothing twice.
    assert_eq!(
        relay(&root, &registry, Some(at.clone()), &asks, &answered),
        0
    );

    // The operator answers from the head.
    let head = root.attach(
        "tui",
        "operator",
        Caps {
            can_decide: true,
            ..Caps::default()
        },
        0,
    );
    answer(&root, &head.head_id, &asks[0].req_id(), 1);
    assert!(
        !root
            .snapshot()
            .open_decisions
            .iter()
            .any(|c| c.req_id == asks[0].req_id()),
        "the card is off the head"
    );
    // The seat's row carries the answer the person chose, in its own words.
    let rows = store.seat_todos(SEAT).unwrap();
    let row = rows
        .iter()
        .find(|r| r.content == "hand the lab1 hosts to another project")
        .expect("the row");
    assert_eq!(
        row.needs,
        vec![TodoNeed::Answered {
            question: "hand them over?".into(),
            reply: "the operator chose \"hold\"".into(),
            ask: None,
        }],
        "the wait is the answer now: {row:?}"
    );
    // And it asks nobody anything any more, so the next pass withdraws nothing and posts nothing.
    assert!(open_asks(&store).is_empty());
    assert_eq!(
        relay(
            &root,
            &registry,
            Some(at.clone()),
            &open_asks(&store),
            &answered
        ),
        0
    );
}

/// A row the seat retires takes its card off the head: the board is the truth, and a question
/// nobody is waiting on any more is not a pending ask.
#[test]
fn a_question_the_seat_takes_back_is_withdrawn_from_the_head() {
    let (_dir, at, registry) = world("withdraw");
    let store = at.open().unwrap();
    let root = registry.get(MAIN).unwrap();
    let answered = Answered::default();
    let asks = open_asks(&store);
    relay(&root, &registry, Some(at.clone()), &asks, &answered);
    assert_eq!(root.snapshot().open_decisions.len(), 1);

    store
        .put_seat_todos(
            SEAT,
            &[TodoItem {
                content: "hand the lab1 hosts to another project".into(),
                status: TodoStatus::Pending,
                by: TodoBy::Model,
                when: None,
                needs: Vec::new(),
            }],
        )
        .unwrap();
    relay(
        &root,
        &registry,
        Some(at.clone()),
        &open_asks(&store),
        &answered,
    );
    assert!(
        root.snapshot().open_decisions.is_empty(),
        "the card is withdrawn with the question: {:?}",
        root.snapshot().open_decisions
    );
}

// ===== Which daemon shows it (R404) =====

/// The row of the report: waiting on a child the seat started AND on the operator.
fn asking_a_child_and_the_operator() -> TodoItem {
    TodoItem {
        content: "Esc during a `!` run".into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when: None,
        needs: vec![
            TodoNeed::Child { id: CHILD.into() },
            TodoNeed::Operator {
                question: QUESTION.into(),
                options: vec!["interrupt it".into(), "let it run".into()],
            },
        ],
    }
}

/// A store holding the seat's board, the row above on it.
fn store_with_the_row(tag: &str) -> (TempDir, StoreAt) {
    let dir = TempDir::new(&format!("seat-asks-{tag}"));
    let at = StoreAt::File(dir.0.join("sessions.db"));
    let store = at.open().expect("the store");
    store
        .put_seat_todos(SEAT, &[asking_a_child_and_the_operator()])
        .unwrap();
    (dir, at)
}

/// A daemon's config over `dir`'s store, its first session `id`: started for `seat` when that is
/// `Some`, as the bridge starts a seat's child (`--parent-seat`), and the operator's own otherwise.
fn config(dir: &TempDir, id: &str, seat: Option<&str>) -> crate::config::Config {
    let mut cfg = crate::config::Config::for_this_box(&dir.0);
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.parent_seat = seat.map(str::to_string);
    // An unseen project's point is `automode`, which wants an authorisation oracle; no turn runs.
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    cfg
}

/// [`Sessions::open_first`] over `parts`, with `id` registered: a daemon as `harnessd` opens one.
fn open<'a>(
    dir: &TempDir,
    parts: &'a Parts,
    id: &str,
    seat: Option<&str>,
) -> (Arc<Registry>, Sessions<'a>) {
    let cfg = config(dir, id, seat);
    let registry = Registry::new();
    registry
        .create(id.to_string(), "", wiring())
        .expect("the session registers");
    let sessions = Sessions::open_first(parts, cfg, registry.clone())
        .expect("the daemon opens its first session");
    (registry, sessions)
}

/// A daemon whose first session is a seat's child is that seat's, not the operator's: the seat's
/// own question is no card on the child, where the seat's `wait` reads it as an ask it can answer.
/// The row waiting on the child is what made the seat look at that child at all.
#[test]
fn a_seats_question_is_not_a_card_on_the_child_its_row_waits_on() {
    let (dir, at) = store_with_the_row("child");
    let parts = Parts::load(&config(&dir, CHILD, Some(SEAT))).expect("the byte vocabulary");
    let (registry, mut child) = open(&dir, &parts, CHILD, Some(SEAT));

    assert_eq!(
        child.relay_seat_asks(),
        0,
        "nothing is posted on a session a seat started"
    );
    let hub = registry.get(CHILD).expect("the child's hub");
    let open: Vec<_> = hub
        .snapshot()
        .open_decisions
        .into_iter()
        .map(|d| d.req_id)
        .collect();
    assert!(open.is_empty(), "the child holds no card: {open:?}");
    assert!(
        !hub.relayed_ids().iter().any(|id| id.starts_with(PREFIX)),
        "and no relayed one: {:?}",
        hub.relayed_ids()
    );
    assert!(
        registry.pending_asks().pending().is_empty(),
        "nothing is pending for a head that attaches later"
    );
    // The question is still the seat's, open on its board: nothing here answered it.
    let store = at.open().unwrap();
    assert_eq!(open_asks(&store).len(), 1);
}

/// The operator's own daemon shows the seat's question where the operator's heads are, and the
/// operator's answer settles the row: the half the test above must not cost.
#[test]
fn the_operators_daemon_shows_the_seats_question_and_the_answer_settles_the_row() {
    let (dir, at) = store_with_the_row("operator");
    let parts = Parts::load(&config(&dir, MAIN, None)).expect("the byte vocabulary");
    let (registry, mut mine) = open(&dir, &parts, MAIN, None);

    assert_eq!(mine.relay_seat_asks(), 1, "one question, one card");
    let root = registry.get(MAIN).unwrap();
    let card = root
        .snapshot()
        .open_decisions
        .into_iter()
        .next()
        .expect("the question is on the operator's session");
    assert_eq!(card.kind, "question");
    assert_eq!(card.summary, QUESTION);
    assert_eq!(
        card.subagent.as_ref().map(|s| s.handle.as_str()),
        Some(SEAT),
        "naming the seat that asked"
    );

    let head = root.attach(
        "tui",
        "operator",
        Caps {
            can_decide: true,
            ..Caps::default()
        },
        0,
    );
    answer(&root, &head.head_id, &card.req_id, 0);
    let store = at.open().unwrap();
    let rows = store.seat_todos(SEAT).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0].needs,
        vec![
            TodoNeed::Child { id: CHILD.into() },
            TodoNeed::Answered {
                question: QUESTION.into(),
                reply: "the operator chose \"interrupt it\"".into(),
                ask: None,
            },
        ],
        "the operator edge is the answer now, and the child edge is untouched: {rows:?}"
    );
    assert!(open_asks(&store).is_empty());
}

/// R439's second half: the card is on EVERY head of the main session, and an answer given through
/// one of them takes it off all of them - the seat's row is settled once and no head keeps a card
/// whose ask is over.
#[test]
fn an_answer_on_one_head_takes_the_seats_card_off_every_head() {
    let (_dir, at, registry) = world("two-heads");
    let store = at.open().unwrap();
    let asks = open_asks(&store);
    assert_eq!(asks.len(), 1);

    let root = registry.get(MAIN).unwrap();
    let answered = Answered::default();
    assert_eq!(
        relay(&root, &registry, Some(at.clone()), &asks, &answered),
        1
    );
    let caps = Caps {
        can_decide: true,
        ..Caps::default()
    };
    let one = root.attach("tui", "operator", caps.clone(), 0);
    let two = root.attach("tui", "other", caps, 0);
    // Both heads show the card: the view is the session's, and both heads read it.
    assert!(
        root.snapshot()
            .open_decisions
            .iter()
            .any(|c| c.req_id == asks[0].req_id()),
        "the card is on the session for both heads"
    );

    // The operator answers from the first head.
    answer(&root, &one.head_id, &asks[0].req_id(), 0);

    // The row is settled...
    let store = at.open().unwrap();
    assert!(open_asks(&store).is_empty(), "the row carries the answer");
    // ...and the card is off the session - for every head, not just the one that answered.
    assert!(
        root.snapshot().open_decisions.is_empty(),
        "a settled seat card is still on the session's screens: {:?}",
        root.snapshot().open_decisions
    );
    assert!(
        !root.relayed_ids().iter().any(|id| id.starts_with(PREFIX)),
        "and no relay of it is left to be answered twice: {:?}",
        root.relayed_ids()
    );
    let _ = two;
}

/// R439's real shape: the main session was REOPENED while the card was up. The reopened session's
/// hub is handed the card again - the set delivers every open ask to its main - but the relay's
/// sink still carries the OLD hub, so the asker's own close lands there while the reopened
/// session's heads keep the card, and the relay's pass can no longer take it down: the ask left
/// the set's open list when the answer did, and a pass only withdraws what that list still holds.
/// The settle must take the card off the session the answer ARRIVED on.
#[test]
fn an_answer_on_a_reopened_main_takes_the_seats_card_off_every_head() {
    let (_dir, at, registry) = world("reopened");
    let store = at.open().unwrap();
    let asks = open_asks(&store);
    assert_eq!(asks.len(), 1);
    let old = registry.get(MAIN).unwrap();
    let answered = Answered::default();
    assert_eq!(
        relay(&old, &registry, Some(at.clone()), &asks, &answered),
        1
    );

    // The main session reopened: a new hub for the same session, and the set hands it the card.
    let reopened = Hub::new(MAIN);
    registry.pending_asks().set_main(&reopened);
    let caps = Caps {
        can_decide: true,
        ..Caps::default()
    };
    let one = reopened.attach("tui", "operator", caps.clone(), 0);
    let two = reopened.attach("tui", "other", caps, 0);
    assert!(
        reopened
            .snapshot()
            .open_decisions
            .iter()
            .any(|c| c.req_id == asks[0].req_id()),
        "the reopened session shows the card again: {:?}",
        reopened.snapshot().open_decisions
    );

    // The operator answers from the reopened session.
    answer(&reopened, &one.head_id, &asks[0].req_id(), 0);

    // The row is settled...
    let store = at.open().unwrap();
    assert!(open_asks(&store).is_empty(), "the row carries the answer");
    // ...and the card is off the reopened session - for every head on it, not just the answering
    // one, and not only on the old hub the sink still carries.
    assert!(
        reopened.snapshot().open_decisions.is_empty(),
        "the reopened session's heads still show the settled card: {:?}",
        reopened.snapshot().open_decisions
    );
    let _ = (old, two);
}

// ===== A sibling session's question (US-47) =====

const ASKER: &str = "s-asker";
const OTHER_PROJECT: &str = "s-other-project";

fn a_session(
    id: &str,
    title: &str,
    parent: Option<&str>,
    root: &std::path::Path,
) -> letibot_tokencore::store::SessionRecord {
    letibot_tokencore::store::SessionRecord {
        id: id.into(),
        title: Some(title.into()),
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: root.to_string_lossy().into(),
        owner: "operator".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: parent.map(str::to_string),
    }
}

/// The story of 2026-12-24: `/new asker` wrote a row waiting on the operator, and the head back on
/// session 1 showed nothing - no line, alt-h nothing, `/asks` "nothing is waiting on you". The asker's
/// question is a card on the main session, as a seat's is, and the answer settles the asker's own
/// board where its head would have written it. The store is a real daemon's (a data directory), so a
/// session's row carries the project key the relay reads a sibling by.
#[test]
fn a_sibling_sessions_question_is_a_card_on_the_main_session_and_the_answer_settles_its_row() {
    let dir = TempDir::new("seat-asks-sibling");
    let mut cfg = config(&dir, MAIN, None);
    cfg.store = Some(dir.0.clone());
    let parts = Parts::load(&cfg).expect("the byte vocabulary");
    let at = cfg.store_at().expect("the store");
    let (registry, mut mine) = {
        let registry = Registry::new();
        registry
            .create(MAIN.to_string(), "", wiring())
            .expect("the session registers");
        let sessions = Sessions::open_first(&parts, cfg, registry.clone())
            .expect("the daemon opens its first session");
        (registry, sessions)
    };
    let store = at.open().expect("it opens");
    store
        .put_session(&a_session(ASKER, "asker", None, &dir.0))
        .unwrap();
    store
        .put_todos(
            ASKER,
            &[asking(
                "story-tui test: choose the default rounding for div",
                "Round div results to 2 decimals, or leave them exact?",
            )],
        )
        .unwrap();
    // A child of the asker asking too: its question reaches its parent's head, not the main
    // session's card.
    store
        .put_session(&a_session(CHILD, "a child", Some(ASKER), &dir.0))
        .unwrap();
    store
        .put_todos(CHILD, &[asking("the child's row", "may I go on?")])
        .unwrap();
    // A session of ANOTHER project asking: not this daemon's to show. A project key is the hash of
    // a folder's path, twelve hex characters.
    let elsewhere = StoreAt::Set {
        dir: dir.0.clone(),
        key: "0123456789ab".into(),
    };
    let other = elsewhere.open().expect("the other project's file");
    other
        .put_session(&a_session(OTHER_PROJECT, "elsewhere", None, &dir.0))
        .unwrap();
    other
        .put_todos(OTHER_PROJECT, &[asking("elsewhere's row", "not yours?")])
        .unwrap();

    assert_eq!(mine.relay_seat_asks(), 1, "one question, one card");
    let root = registry.get(MAIN).unwrap();
    let cards = root.snapshot().open_decisions;
    assert_eq!(cards.len(), 1, "{cards:?}");
    let card = &cards[0];
    assert!(card.req_id.starts_with(PREFIX), "{}", card.req_id);
    assert_eq!(
        card.subagent.as_ref().map(|s| s.handle.as_str()),
        Some(ASKER),
        "the card names the session that asked"
    );
    assert_eq!(
        card.summary,
        "Round div results to 2 decimals, or leave them exact?"
    );
    assert!(
        card.because.contains("another session of this daemon"),
        "{}",
        card.because
    );

    // The operator answers from the main session's head, as alt-h's card does.
    let head = root.attach(
        "tui",
        "operator",
        Caps {
            can_decide: true,
            ..Caps::default()
        },
        0,
    );
    answer(&root, &head.head_id, &card.req_id, 0);
    let rows = store.todos(ASKER).unwrap();
    assert_eq!(
        rows[0].needs,
        vec![TodoNeed::Answered {
            question: "Round div results to 2 decimals, or leave them exact?".into(),
            reply: "the operator chose \"go ahead\"".into(),
            ask: None,
        }],
        "the asker's row carries the answer its own head would have written: {rows:?}"
    );
    assert!(
        root.snapshot().open_decisions.is_empty(),
        "the card is off the main session"
    );
    // The child's and the other project's questions are untouched.
    assert_eq!(
        store.todos(CHILD).unwrap()[0].needs.len(),
        1,
        "the child's ask is its parent's"
    );
    assert_eq!(
        other.todos(OTHER_PROJECT).unwrap()[0].needs.len(),
        1,
        "another project's ask is another daemon's"
    );
    assert_eq!(mine.relay_seat_asks(), 0, "nothing left to post");
}
