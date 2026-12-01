//! An option of `ask_user_question` may carry the operator's own `/` verb, and choosing it runs
//! that line through the door their keystroke uses: queued as their command, answered as their
//! act, never run by the model's tool runtime.
//!
//! The bug was an option that read as a button - "Approve it now - /queue approve m-…" - and did
//! nothing when the operator picked it. The first test is a real repository, store and session, so
//! the approval lands on a real review row rather than being reported.

use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::answers::{Answers, HeadQuestioner};
use letibot_harnessd::config::Config;
use letibot_harnessd::{Dialect, Parts, Sessions};
use letibot_sessionlog::hub::{CommandKind, Hub, Reply};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::question::QuestionAnswer as WireAnswer;
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{MergePriority, NewReview, ReviewKind, ReviewState, Store};
use letibot_tools::builtins::intent::{AskError, Question, QuestionAnswer, Questioner};

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let p = letibot_sessionlog::testing::scratch(&format!("letibot-answer-verb-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("a temp dir");
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A repository with `main` and a branch under review: `/queue approve` reads the branch's head,
/// so a row whose branch does not exist cannot be approved at all.
fn a_repository_with_a_branch(ws: &std::path::Path) {
    let git = |args: &[&str]| {
        let out = letibot_tools::testing::git(ws)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(ws.join("a.txt"), "one\n").expect("a file");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first"]);
    git(&["branch", "agent/r-one"]);
}

/// A parked review of that branch, which is the state an operator's approval moves.
fn parked_review(store: &Store, id: &str, repository: &str) {
    store
        .enqueue_review(
            &NewReview {
                id: id.into(),
                repository: repository.into(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-child".into(),
                branch: "agent/r-one".into(),
                worktree: None,
                base_sha: String::new(),
                head_sha: String::new(),
                brief: String::new(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .unwrap();
    assert!(
        store
            .move_review(
                id,
                ReviewState::Waiting,
                ReviewState::Rejected,
                &letibot_tokencore::store::Move::new("test", "rejected"),
                2,
            )
            .unwrap()
    );
}

fn deciding() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

/// The question a model asks when it has reached the one decision that is not its own.
fn land_it(verb: &str) -> Question {
    Question {
        text: "the review is rejected and the branch is green; land it?".into(),
        options: vec!["Leave it parked".into(), "Approve it now".into()],
        verbs: vec![None, Some(verb.into())],
        because: "only a person may approve over a reviewer".into(),
        default: None,
        timeout: None,
    }
}

/// The question card, once it reaches the hub.
fn open_question(hub: &Arc<Hub>) -> String {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(d) = hub
            .snapshot()
            .open_decisions
            .into_iter()
            .find(|d| d.kind == "question")
        {
            return d.req_id;
        }
        assert!(
            Instant::now() < until,
            "no question card reached the hub in 10s"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Ask on the tool's thread and answer from this one, as a head does: `ask` holds the worker,
/// the card reaches the hub, and the answer reaches the waiter through the sink. The second
/// field is what the questioner says the answer ran, which is what the tool's payload carries.
fn ask_and_answer(
    hub: &Arc<Hub>,
    answers: &Arc<Answers>,
    q: &Question,
    head: &str,
    chose: usize,
) -> (Result<(QuestionAnswer, String), AskError>, Option<String>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (h, a, q2) = (hub.clone(), answers.clone(), q.clone());
    std::thread::spawn(move || {
        let questioner = HeadQuestioner::new(h, a);
        let got = questioner.ask(&q2);
        let _ = tx.send((got, questioner.take_verb_run()));
    });
    let req = open_question(hub);
    hub.submit(
        head,
        "c1",
        hub.head_seq(),
        CommandKind::Answer {
            req_id: req,
            reply: Reply::Question(WireAnswer {
                option: Some(chose),
                note: None,
                free: None,
                abstain: false,
            }),
        },
    );
    rx.recv_timeout(Duration::from_secs(20))
        .expect("the ask returns once the card is answered")
}

/// The whole chain: the card, the choice, the command it queued, and the row it moved - with the
/// decider written down as the operator's.
#[test]
fn choosing_the_verb_option_approves_the_row_as_the_operators_own_command() {
    let dir = TempDir::new("approve");
    let ws = dir.0.join("ws");
    std::fs::create_dir_all(&ws).expect("the workspace");
    a_repository_with_a_branch(&ws);
    let key = letibot_harnessd::mergequeue::git::repository_key(&ws).expect("a repository key");
    let store = Store::open(&dir.0.join("sessions.db")).expect("the store opens");
    parked_review(&store, "r-one", &key);

    let mut cfg = Config::for_this_box(&ws);
    cfg.dialect = Dialect::Qwen;
    // The byte vocabulary: no turn runs here, so no GGUF is needed.
    cfg.vocab_gguf = None;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.socket = dir.0.join("d.sock");
    cfg.session_id = "answer-verb".into();
    let session = cfg.session_id.clone();
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");

    // The test answers the card, so it installs the sink it answers through, and a head whose
    // identity is a person's - the same identity a typed keystroke carries.
    let hub = registry.get(&session).expect("the session's hub");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", deciding(), 0).head_id;

    let (got, ran) = ask_and_answer(&hub, &answers, &land_it("/queue approve r-one"), &head, 1);
    let (a, by) = got.expect("the person answered");
    assert_eq!(a.option, Some(1), "{a:?}");
    assert_eq!(by, "deadtrickster", "the answerer is read from the head");
    let ran = ran.expect("the answer chose the option that carries a verb");
    assert!(ran.contains("/queue approve r-one"), "{ran}");
    assert!(ran.contains("their act"), "not said as theirs: {ran}");

    // The keystroke, as the command the head itself would have sent - and the operator's voice,
    // which is what makes the verb theirs rather than the session's.
    let cmd = hub
        .try_command()
        .expect("the answer queued the operator's command");
    match &cmd.kind {
        CommandKind::Slash { line } => assert_eq!(line, "queue approve r-one"),
        other => panic!("an operator verb is a slash line, not {other:?}"),
    }
    assert_eq!(cmd.identity, "deadtrickster");
    assert!(cmd.peer().is_none(), "a peer's act is not the operator's");

    // The test is the worker: the command runs when the turn ends, which is what it waits for.
    sessions.dispatch(&session, &cmd);

    let row = store
        .review_row("r-one")
        .unwrap()
        .expect("the row is there");
    assert_eq!(row.state, ReviewState::Approved, "{row:?}");
    assert_eq!(
        row.verdict_by.as_deref(),
        Some("operator:answer-verb"),
        "the decider is the operator's, in the session they decided in"
    );
}

/// Words of their own are an answer and not a keystroke: no command is queued.
#[test]
fn an_answer_that_chose_nothing_runs_nothing() {
    let hub = Hub::new("s-abstain");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", deciding(), 0).head_id;
    let q = land_it("/queue approve r-one");

    let (tx, rx) = std::sync::mpsc::channel();
    let (h, a, q2) = (hub.clone(), answers.clone(), q.clone());
    std::thread::spawn(move || {
        let questioner = HeadQuestioner::new(h, a);
        let got = questioner.ask(&q2);
        let _ = tx.send((got, questioner.take_verb_run()));
    });
    let req = open_question(&hub);
    hub.submit(
        &head,
        "c1",
        hub.head_seq(),
        CommandKind::Answer {
            req_id: req,
            reply: Reply::Question(WireAnswer {
                option: None,
                note: None,
                free: Some("leave it, I will look tonight".into()),
                abstain: false,
            }),
        },
    );
    let (got, ran) = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the ask returns");
    assert!(got.is_ok(), "{got:?}");
    assert!(ran.is_none(), "a typed answer is not a keystroke: {ran:?}");
    assert!(hub.try_command().is_none(), "a command was queued anyway");
}

/// An abstention is an answer and still not a keystroke: the ladder was refused, not pressed,
/// so nothing runs.
#[test]
fn an_abstention_runs_no_verb() {
    let hub = Hub::new("s-abstained");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", deciding(), 0).head_id;

    let (tx, rx) = std::sync::mpsc::channel();
    let (h, a, q2) = (
        hub.clone(),
        answers.clone(),
        land_it("/queue approve r-one"),
    );
    std::thread::spawn(move || {
        let questioner = HeadQuestioner::new(h, a);
        let got = questioner.ask(&q2);
        let _ = tx.send((got, questioner.take_verb_run()));
    });
    let req = open_question(&hub);
    hub.submit(
        &head,
        "c1",
        hub.head_seq(),
        CommandKind::Answer {
            req_id: req,
            reply: Reply::Question(WireAnswer {
                option: None,
                note: None,
                free: None,
                abstain: true,
            }),
        },
    );
    let (got, ran) = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the ask returns");
    assert!(got.is_ok(), "{got:?}");
    assert!(ran.is_none(), "nobody pressed the key: {ran:?}");
    assert!(hub.try_command().is_none(), "an abstention queued the verb");
}

/// A default taken on silence is the model's own choice with nobody's keystroke behind it: the
/// ask fails, and no command is queued even though the default IS the verb option.
#[test]
fn a_default_taken_on_silence_queues_no_verb() {
    let hub = Hub::new("s-silent");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    hub.attach("tui", "deadtrickster", deciding(), 0);
    let mut q = land_it("/queue approve r-one");
    q.default = Some(1);
    q.timeout = Some(Duration::from_millis(300));

    let err = HeadQuestioner::new(hub.clone(), answers.clone())
        .ask(&q)
        .expect_err("nobody answered");
    assert!(matches!(err, AskError::Expired(_)), "{err:?}");
    assert!(
        hub.try_command().is_none(),
        "a default the model gave queued the operator's verb"
    );
}

/// A seat whose words are an agent's may answer a card, and its answer is an answer; it is not
/// the operator's keystroke, so the verb stays unrun. This is the whole reason the offer is safe
/// to make: a model that answers its own question still cannot approve its own branch.
#[test]
fn an_agents_seat_answering_the_card_runs_no_verb() {
    let hub = Hub::new("s-needy");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    // A deciding head whose identity is an agent's - the shape `ask_question` already reads
    // when it files a bridge seat's answer as `agent` rather than `human`.
    let head = hub.attach("remote", "agent:s-needy", deciding(), 0).head_id;

    let (got, ran) = ask_and_answer(&hub, &answers, &land_it("/queue approve r-one"), &head, 1);
    assert!(got.is_ok(), "{got:?}");
    let (a, by) = got.unwrap();
    assert_eq!(a.option, Some(1), "{a:?}");
    assert_eq!(by, "agent:s-needy");
    let ran = ran.expect("the answer chose the verb option, and is told what became of it");
    assert!(ran.contains("NOT run"), "{ran}");
    assert!(ran.contains("agent:s-needy"), "{ran}");
    assert!(
        hub.try_command().is_none(),
        "an agent's answer queued the operator's verb anyway"
    );
}

/// A verb the operator could not type is refused before the card is posted, naming the option:
/// the ask would otherwise promise a keystroke and deliver none. A verb they really do type is
/// accepted, so the check refuses rather than guesses.
#[test]
fn an_option_verb_this_daemon_does_not_answer_is_refused_before_the_card() {
    let hub = Hub::new("s-refused");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let _head = hub.attach("tui", "deadtrickster", deciding(), 0);

    let err = HeadQuestioner::new(hub.clone(), answers.clone())
        .ask(&land_it("/frobnicate r-one"))
        .expect_err("the ask is refused");
    assert!(matches!(err, AskError::Unaskable(_)), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("Approve it now"), "{text}");
    assert!(text.contains("/frobnicate r-one"), "{text}");
    assert!(
        hub.snapshot()
            .open_decisions
            .iter()
            .all(|d| d.kind != "question"),
        "a refused ask still posted a card"
    );

    // And a verb this daemon does answer is accepted: the check refuses, it does not guess.
    let hub2 = Hub::new("s-accepted");
    let answers2 = Arc::new(Answers::new());
    hub2.set_answer_sink(answers2.clone());
    let head2 = hub2.attach("tui", "deadtrickster", deciding(), 0).head_id;
    let (got, ran) = ask_and_answer(
        &hub2,
        &answers2,
        &land_it("/queue veto r-one the tests are red"),
        &head2,
        0,
    );
    assert!(
        got.is_ok(),
        "a verb this daemon answers was refused: {got:?}"
    );
    assert!(ran.is_none(), "the option chosen carries no verb");
}
