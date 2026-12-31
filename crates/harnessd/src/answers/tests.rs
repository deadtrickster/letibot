use super::*;
use letibot_sessionlog::protocol::{Caps, REJECT_EXPIRED_DECISION, ServerFrame};
use letibot_sessionlog::view::OpenDecision;

pub(super) fn request() -> AdjudicationRequest {
    use letibot_tools::adjudicate::{ActionClass, Tier};
    use letibot_tools::schema::Access;
    AdjudicationRequest {
        scripts: Vec::new(),
        preview: Vec::new(),
        id: "adj-1".into(),
        session_id: "s".into(),
        turn_id: "t1".into(),
        call_id: "c1".into(),
        agent: "a".into(),
        tool: "write".into(),
        target: "src/main.rs".into(),
        class: ActionClass::host(Access::Write, true, false),
        summary: "`write` wants write access to `src/main.rs`".into(),
        arguments: serde_json::json!({"path": "src/main.rs"}),
        arguments_digest: "fnv1a:0".into(),
        boundary_facts: vec!["workspace: /tmp/p".into()],
        kind: RequestKind::Permission,
        options: letibot_tools::adjudicate::permission_options(&letibot_tools::adjudicate::Offer {
            derived: Some("src/main.rs".into()),
            program: letibot_tools::adjudicate::NO_PROGRAM.into(),
            session: false,
            note: Some("not offered for the session: a fixture".into()),
        }),
        options_note: Some("not offered for the session: a fixture".into()),
        on_timeout: OnTimeout::Deny,
        tier: Tier::MayApprove,
        resolved: true,
        baseline: "writes one file inside the project".into(),
        trail: Default::default(),
        prior: Vec::new(),
        examples: Vec::new(),
        brief_variant: letibot_tools::authorise::BriefVariant::AskedForIt,
        agent_claim: None,
        reading: None,
        shape: None,
        advice: None,
    }
}

fn open_of(hub: &Arc<Hub>) -> Vec<OpenDecision> {
    hub.snapshot().open_decisions
}

/// The decision reaches a head, the head answers through the frame that already existed, and
/// the tool thread - which is not the thread the answer arrived on - wakes with it.
#[test]
fn a_head_answers_a_decision_the_daemons_stdin_could_not() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", Caps::default(), 0);

    // One value for the adjudicator's budget and the answerer's patience.
    let budget = Duration::from_secs(10);
    let adj = HeadAdjudicator::new(hub.clone(), answers.clone()).with_budget(budget);
    let req = request();

    // The head's side, on its own thread: wait for the question to appear, then
    // answer it the way `letibot-tui` does.
    let hub2 = hub.clone();
    let head_id = head.head_id.clone();
    // No second deadline: the answerer stops when the adjudicator it is racing has returned
    // and the failure is then the assertion below, which is a statement about the code rather
    // than about the load on the box.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            let open = hub2.snapshot().open_decisions;
            if let Some(d) = open.first() {
                // And it is this session's own card, not a subagent's: the attribution field
                // is `None` for every ask that is not a child's.
                assert!(
                    d.subagent.is_none(),
                    "this session's own call was labelled a subagent's: {:?}",
                    d.subagent
                );
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Permission {
                            option_id: "allow_once".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // The adjudicator returned before a decision was ever open. Not a panic: whatever it
        // returned is what the assertions below read.
        false
    });

    let d = adj.decide(&req);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let submitted = answerer.join().unwrap();
    assert!(submitted, "the head never got to answer: {d:?}");

    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(d.by.contains("deadtrickster"), "{}", d.by);
    assert!(
        open_of(&hub).is_empty(),
        "an answered decision is off the head's screen"
    );
}

/// `leticode_answer` is a SEAT's answer: the bridge attaches a `remote` head under `MCP_IDENTITY`
/// and answers with the same `ClientFrame::Answer` an operator's head sends. One socket frame, one
/// sink, one `settle` - so a `grant read` a seat gives is read by the same gate code a person's is,
/// and only the attribution differs. That is the door the report's card came through, and the reason
/// its answer landed on a session whose tree a package started (`Hub::submit`'s own rule: a
/// program's answer to a permission is consent only there).
#[test]
fn a_seats_answer_and_a_persons_take_the_same_door_and_differ_only_in_who() {
    fn answered(
        kind: &'static str,
        identity: &'static str,
        by_a_package: bool,
    ) -> AdjudicationDecision {
        let hub = Hub::new("s");
        hub.set_started_by_a_package(by_a_package);
        let answers = Arc::new(Answers::new());
        hub.set_answer_sink(answers.clone());
        let head = hub.attach(kind, identity, Caps::default(), 0);
        let adj =
            HeadAdjudicator::new(hub.clone(), answers.clone()).with_budget(Duration::from_secs(10));
        let mut req = request();
        // The rung a read-only card offers, so the answer names an option this request HAS: a
        // non-conforming answer never opens the gate, and would prove nothing about the door.
        req.options.splice(
            1..1,
            letibot_tools::adjudicate::read_grant_rungs(std::path::Path::new("/tmp/p/logs")),
        );
        let hub2 = hub.clone();
        let head_id = head.head_id.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        let answerer = std::thread::spawn(move || {
            while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
                if let Some(d) = hub2.snapshot().open_decisions.first() {
                    let frame = hub2.submit(
                        &head_id,
                        "c1",
                        0,
                        letibot_sessionlog::hub::CommandKind::Answer {
                            req_id: d.req_id.clone(),
                            reply: Reply::Permission {
                                option_id: "grant_read".into(),
                                pattern: None,
                                note: None,
                                bounded: false,
                            },
                        },
                    );
                    assert!(
                        !matches!(
                            frame,
                            letibot_sessionlog::protocol::ServerFrame::Rejected { .. }
                        ),
                        "the answer was accepted by the hub: {frame:?}"
                    );
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            false
        });
        let d = adj.decide(&req);
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            answerer.join().unwrap(),
            "the card was never answered: {d:?}"
        );
        d
    }

    let person = answered("tui", "deadtrickster", false);
    let seat = answered("remote", letibot_sessionlog::MCP_IDENTITY, true);
    assert_eq!(
        person.outcome,
        DecisionOutcome::Selected {
            option_id: "grant_read".into()
        },
        "{person:?}"
    );
    assert_eq!(
        person.outcome, seat.outcome,
        "one door: the answer settles the same rung whoever sent it"
    );
    assert!(person.by.starts_with("human:"), "{}", person.by);
    assert_eq!(seat.by, "agent:letibot-mcp", "a seat is filed as a seat");
    assert!(
        seat.basis
            .contains("the agent seat `letibot-mcp` (not the operator)"),
        "and the row says a person did not answer it: {}",
        seat.basis
    );
}

/// The memory card above the ceiling, answered by a person in a head: the ask the model made is
/// the card, the option they pick is the grant, and what they granted the session covers the next
/// ask without a second card.
#[test]
fn a_head_answers_the_memory_card_above_the_ceiling() {
    use letibot_tools::exec::memory::{Machine, Meminfo, MemoryAsk, MemoryGrant};
    use letibot_tools::{AdjudicatedGate, Gate as _};
    const GIB: u64 = 1 << 30;
    let ask = |gib: u64| MemoryAsk {
        command: "cargo test --workspace --no-fail-fast".into(),
        bytes: Some(gib * GIB),
        ceiling: Some(8 * GIB),
        machine: Machine::Here(Some(Meminfo {
            total: 128 * GIB,
            available: 60 * GIB,
            swap_free: 0,
        })),
    };

    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", Caps::default(), 0);
    let budget = Duration::from_secs(10);
    let adj = HeadAdjudicator::new(hub.clone(), answers.clone()).with_budget(budget);
    let mut gate = AdjudicatedGate::new(Box::new(adj));

    // The head's side: one answer, and it counts the cards it was shown, so a second ask that
    // needed one would be a second card here.
    let cards = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (hub2, head_id) = (hub.clone(), head.head_id.clone());
    let (seen, stop2) = (cards.clone(), stop.clone());
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(d) = hub2.snapshot().open_decisions.first() {
                // The card carries the amount and the box, and the options are the two grants.
                assert!(d.summary.contains("16 GiB of memory"), "{}", d.summary);
                assert!(
                    d.options
                        .iter()
                        .any(|o| o.option_id == "grant_memory_session"),
                    "{:?}",
                    d.options
                );
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Permission {
                            option_id: "grant_memory_session".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    assert_eq!(
        gate.grant_memory(&ask(16)),
        MemoryGrant::Granted,
        "the person granted what the model asked for"
    );
    assert_eq!(
        gate.grant_memory(&ask(12)),
        MemoryGrant::Granted,
        "the session grant covers a smaller ask, so a build is not asked about twice"
    );
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    answerer.join().expect("the answerer thread");
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one card for the pair: the second ask never reached a head"
    );
    assert!(
        open_of(&hub).is_empty(),
        "the answered card is off the screen"
    );
}

// ---- `ask_user_question`: the other vocabulary, the same rendezvous -----

fn a_question() -> Question {
    Question {
        text: "which database should the migration target?".into(),
        options: vec!["postgres".into(), "sqlite".into()],
        because: "the two need different migration files".into(),
        ..Default::default()
    }
}

/// The verb an option carries is judged by the daemon's own `Slash::parse` - the vocabulary the
/// queued line meets when the person chooses it: a host-side verb (`read`) or a builtin's (`todo`)
/// is refused at ask time, not answered "no such verb" after the keystroke (the review's gap).
#[test]
fn a_verb_the_daemon_does_not_answer_is_refused_at_ask_time() {
    let q = Question {
        options: vec!["Approve it".into(), "Read it".into(), "Note it".into()],
        verbs: vec![
            Some("/queue approve m-1".into()),
            Some("/read notes.md".into()),
            Some("/todo buy milk".into()),
        ],
        ..a_question()
    };
    let why = untypeable_verb(&q).expect("a host verb is refused");
    assert!(why.contains("option 1"), "{why}");
    assert!(why.contains("`read` is no verb"), "{why}");
    // The daemon's own verbs pass, with and without the slash, and a builtin's alone is refused.
    let ok = Question {
        options: vec!["a".into(), "b".into()],
        verbs: vec![Some("gate ok 1".into()), Some("/nag pause 30m".into())],
        ..a_question()
    };
    assert_eq!(
        untypeable_verb(&ok),
        None,
        "{}",
        untypeable_verb(&ok).unwrap_or_default()
    );
    let todo = Question {
        options: vec!["a".into()],
        verbs: vec![Some("/todo x".into())],
        ..a_question()
    };
    assert!(
        untypeable_verb(&todo).is_some(),
        "a builtin's verb is not the daemon's"
    );
}

/// Every tool `intent::register_into` seats on a session must pass the provider's schema door:
/// Gemini refuses `oneOf` by name, and the ask tool's union was spelled that way once, so every
/// round on a Gemini session failed. The whole set is walked, so the next bad spelling is caught here.
#[test]
fn every_seated_intent_tool_schema_passes_the_gemini_door() {
    let mut reg = letibot_tools::Registry::new();
    letibot_tools::builtins::intent::register_into(
        &mut reg,
        &letibot_tools::builtins::intent::Wiring::standalone(),
    )
    .expect("the intent tools register");
    let schemas = reg.schemas();
    assert!(schemas.iter().any(|s| s.name == "ask_user_question"));
    for s in &schemas {
        letibot_provider::gemini::schema(&s.parameters, &s.name)
            .unwrap_or_else(|e| panic!("{}: {e}", s.name));
    }
}

/// `ask_user_question` reaching a person, end to end inside the daemon: the question is
/// posed as a card with its choices, the head answers it, and the tool thread wakes with
/// the answer and who gave it. The attribution is not a formality
#[test]
fn a_head_answers_a_question_and_the_answer_carries_who_gave_it() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", Caps::default(), 0);

    let budget = Duration::from_secs(10);
    let q = a_question();
    let asker = HeadQuestioner::new(hub.clone(), answers.clone()).with_budget(budget);

    // The head's side, on its own thread: wait for the card, check it is a question
    // with the model's own choices on it, and answer it the way `letibot-tui` does.
    let hub2 = hub.clone();
    let head_id = head.head_id.clone();
    let seen = Arc::new(std::sync::Mutex::new(None));
    let seen2 = seen.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            let open = hub2.snapshot().open_decisions;
            if let Some(d) = open.first() {
                *seen2.lock().unwrap() = Some(d.clone());
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Question(
                            letibot_sessionlog::question::QuestionAnswer::choosing(1)
                                .with_note("only for the CUDA box"),
                        ),
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });

    let got = asker.ask(&q);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let submitted = answerer.join().unwrap();
    assert!(submitted, "the head never got the question: {got:?}");

    let (a, by) = got.expect("the head answered");
    assert_eq!(a.option, Some(1), "the choice came back as an index");
    assert_eq!(a.note.as_deref(), Some("only for the CUDA box"));
    assert_eq!(a.free, None);
    assert!(!a.abstain);
    assert_eq!(by, "deadtrickster", "the answer is attributed to nobody");

    // The card is the surface, and it is the card the composer answers: a `question` whose
    // ladder is its plain-text `choices`, which is why the hub validates an answer against
    // `choices` and not `options`.
    let card = seen.lock().unwrap().clone().expect("the card was seen");
    assert_eq!(card.kind, "question");
    assert_eq!(card.summary, q.text);
    assert_eq!(card.choices, q.options);
    assert_eq!(card.because, q.because);
    assert!(card.options.is_empty(), "a question has no ladder");
    assert!(card.deadline.is_some(), "a question expires like any ask");

    // And it is off the head's screen, with the answer recorded against it.
    assert!(
        open_of(&hub).is_empty(),
        "an answered question is off the head's screen"
    );
    let settled = hub
        .snapshot()
        .settled_decisions
        .into_iter()
        .find(|d| d.req_id == card.req_id)
        .expect("the answer is on the log");
    assert_eq!(settled.by.kind, "human");
    assert_eq!(settled.by.identity, "deadtrickster");
    assert!(
        settled.basis.contains("chose option 1: sqlite")
            && settled.basis.contains("only for the CUDA box"),
        "the basis is not what the person said: {}",
        settled.basis
    );
}

/// What a child of this test binary reads to become "a daemon that has just started": the file it
/// writes its first question ids to. A file and not stdout, because `--nocapture` puts libtest's
/// `test <name> ... ` banner in front of whatever a test prints first.
const ID_CHILD: &str = "LETIBOT_HARNESSD_QUESTION_ID_CHILD";
const ID_CHILD_TEST: &str =
    "answers::tests::a_restarted_daemon_never_asks_with_an_id_it_already_used";

/// A question id is the only thing head-api remembers a card by: the `answered` set is keyed by
/// `(session, req_id)` and lives as long as head-api, not as long as the daemon that raised the
/// card. A restart resets the counter the id is built from, so the resumed session's first ask
/// carries an id the dead daemon already asked with, and head-api drops the new card as one
/// already answered - nobody is asked, and the wait hangs. Two daemon starts may therefore never
/// hand out the same id for one session. A child of this binary is what a restart is from the
/// inside: a second process, whose counter starts at 1 again.
#[test]
fn a_restarted_daemon_never_asks_with_an_id_it_already_used() {
    if let Ok(where_to) = std::env::var(ID_CHILD) {
        // The child's whole life, as far as ids go: three questions of one session.
        let ids: Vec<String> = (0..3).map(|_| question_id("s-1")).collect();
        std::fs::write(&where_to, ids.join("\n"))
            .unwrap_or_else(|e| panic!("the child cannot write its ids to {where_to}: {e}"));
        return;
    }
    let asked_by_one_daemon = |tag: &str| -> Vec<String> {
        let file =
            std::env::temp_dir().join(format!("letibot-question-ids-{}-{tag}", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", ID_CHILD_TEST, "--test-threads=1"])
            .env(ID_CHILD, &file)
            .output()
            .expect("the child daemon runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success(),
            "the child daemon failed: {}",
            one_line(&said)
        );
        let wrote = std::fs::read_to_string(&file).unwrap_or_else(|e| {
            panic!(
                "the child daemon wrote no ids to {}: {e}\nit said: {}",
                file.display(),
                one_line(&said)
            )
        });
        let _ = std::fs::remove_file(&file);
        wrote.lines().map(str::to_string).collect()
    };
    // The first daemon's ids are what head-api keeps across the restart.
    let answered = asked_by_one_daemon("first");
    let after_the_restart = asked_by_one_daemon("second");
    assert_eq!(answered.len(), 3, "the first daemon asked: {answered:?}");
    assert_eq!(
        after_the_restart.len(),
        3,
        "the restarted daemon asked: {after_the_restart:?}"
    );
    let reused: Vec<&String> = after_the_restart
        .iter()
        .filter(|id| answered.contains(id))
        .collect();
    assert!(
        reused.is_empty(),
        "the restarted daemon asked with {reused:?}, ids the daemon before it asked with \
         ({answered:?}); head-api keys its answered set by (session, req_id), so it reads the \
         new card as one already answered and the person is never asked"
    );
}

/// Every reader of a question id cuts it at the last `-`: `owner_of` knows this session's own by
/// the `q-<session>-` prefix, and `a_siblings_card` reads the asker off everything in front of
/// the number and requires digits behind it. So the id stays `q-<session>-` and one run of
/// digits, and that run is a clock reading rather than a count that restarts at 1.
#[test]
fn a_question_id_names_the_asker_and_ends_in_one_run_of_digits() {
    let session = "s-1798705730122890867";
    let id = question_id(session);
    let number = id
        .strip_prefix(&format!("q-{session}-"))
        .unwrap_or_else(|| panic!("not this session's own question id: {id}"));
    assert!(
        !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()),
        "everything after the last `-` has to be the number, or a reader takes part of it for \
         the asker: {id}"
    );
    let n: u64 = number
        .parse()
        .unwrap_or_else(|e| panic!("{id} does not end in a number: {e}"));
    assert!(
        n > 1_000_000_000_000,
        "{id} ends in a count, not in a start instant: a restarted daemon counts from 1 again \
         and asks with an id the daemon before it asked with, which head-api still remembers"
    );
    assert_ne!(id, question_id(session), "two asks of one session, one id");
}

/// The exchange is recorded where the session can write it down, and only an answer is: what a
/// session turns into the operator's own row is what a person said, and a question nobody
/// answered is not something they said.
#[test]
fn a_questioner_records_the_exchange_it_carried_and_nothing_for_a_refusal() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", Caps::default(), 0);
    let q = a_question();
    let log: AskLog = Default::default();
    let asker = HeadQuestioner::new(hub.clone(), answers.clone())
        .with_budget(Duration::from_secs(10))
        .with_ask_log(log.clone());

    let hub2 = hub.clone();
    let head_id = head.head_id.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(d) = hub2.snapshot().open_decisions.first() {
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Question(
                            letibot_sessionlog::question::QuestionAnswer::choosing(0),
                        ),
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });
    let got = asker.ask(&q);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(answerer.join().unwrap(), "the head never got the question");
    assert!(got.is_ok(), "{got:?}");

    let held = log
        .lock()
        .unwrap()
        .clone()
        .expect("the exchange is recorded");
    assert_eq!(held.question.text, q.text, "the question it answered");
    assert_eq!(held.question.options, q.options);
    assert_eq!(held.answer.option, Some(0));
    assert_eq!(
        held.by, "deadtrickster",
        "the answer is attributed to nobody"
    );

    // A refusal records nothing: no head is attached to this hub, so the ask refuses before
    // anybody is posted to.
    let bare = Hub::new("bare");
    let log: AskLog = Default::default();
    let asker = HeadQuestioner::new(bare, Arc::new(Answers::new()))
        .with_budget(Duration::from_secs(1))
        .with_ask_log(log.clone());
    let refused = asker.ask(&q);
    assert!(matches!(refused, Err(AskError::NoHead(_))), "{refused:?}");
    assert!(
        log.lock().unwrap().is_none(),
        "a question nobody answered left a record to attribute to somebody"
    );
}

/// An abstention travels the whole way and is not silence: what comes back is the abstention
/// itself rather than an error, which lets the tool report `Abstained` rather than `not_run`.
#[test]
fn an_abstention_is_an_answer_that_reaches_the_tool_as_one() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", Caps::default(), 0);
    let budget = Duration::from_secs(10);
    let q = a_question();
    let asker = HeadQuestioner::new(hub.clone(), answers.clone()).with_budget(budget);

    let hub2 = hub.clone();
    let head_id = head.head_id.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            let open = hub2.snapshot().open_decisions;
            if let Some(d) = open.first() {
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Question(
                            letibot_sessionlog::question::QuestionAnswer::abstaining(),
                        ),
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });

    let got = asker.ask(&q);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(answerer.join().unwrap(), "the head never got the question");

    let (a, by) = got.expect("an abstention is an answer, not a failure to answer");
    assert!(a.abstain, "{a:?}");
    assert_eq!(by, "deadtrickster");
    // And the log says what they did rather than leaving it as a bare id.
    let settled = hub
        .snapshot()
        .settled_decisions
        .into_iter()
        .next()
        .expect("the abstention is on the log");
    assert!(
        settled.basis.contains("abstained"),
        "the head cannot tell this from an empty answer: {}",
        settled.basis
    );
}

/// A free reply travels the whole way as the person's own words: the card's `Reply…` row and the
/// bridge's `free:<words>` send the same frame, the questioner gets it as `free` with no option,
/// and the log says what they said - never one of the options the model offered.
#[test]
fn a_free_reply_reaches_the_questioner_as_the_persons_own_words() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "deadtrickster", Caps::default(), 0);
    let budget = Duration::from_secs(10);
    let q = a_question();
    let asker = HeadQuestioner::new(hub.clone(), answers.clone()).with_budget(budget);

    let hub2 = hub.clone();
    let head_id = head.head_id.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            let open = hub2.snapshot().open_decisions;
            if let Some(d) = open.first() {
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Question(letibot_sessionlog::question::QuestionAnswer::free(
                            "neither — split it",
                        )),
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });

    let got = asker.ask(&q);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(answerer.join().unwrap(), "the head never got the question");

    let (a, by) = got.expect("words of their own are an answer");
    assert_eq!(
        a,
        QuestionAnswer::free("neither — split it"),
        "not one of the options: {a:?}"
    );
    assert_eq!(by, "deadtrickster");
    let settled = hub
        .snapshot()
        .settled_decisions
        .into_iter()
        .next()
        .expect("the reply is on the log");
    assert!(
        settled.basis.contains("and said: neither — split it"),
        "the model reads the person's own words: {}",
        settled.basis
    );
}

/// No head, and it refuses by name rather than waiting out a deadline: the ask must not hang
/// and must not invent an answer. Measured, because a refusal that took the budget would pass
/// a test that only looked at the error.
#[test]
fn a_question_with_no_head_refuses_by_name_and_does_not_wait() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    // No `attach`, so nobody can decide: the hub's own answer.
    let budget = Duration::from_secs(30);
    let asker = HeadQuestioner::new(hub.clone(), answers).with_budget(budget);
    let started = std::time::Instant::now();
    let refused = asker.ask(&a_question());
    let took = started.elapsed();
    let err = refused.expect_err("nobody was there to answer");
    assert!(matches!(err, AskError::NoHead(_)), "{err:?}");
    let said = err.to_string();
    assert!(said.contains("NOBODY was asked"), "{said}");
    assert!(said.contains("still open"), "{said}");
    assert!(
        !said.to_lowercase().contains("best judg"),
        "the survey's failure, reproduced: {said}"
    );
    // A wall-clock bound, kept on purpose: the fact is "did not sit out the deadline", and the
    // only reading of that is a clock. Half the budget is slack over a refusal measured in
    // microseconds, while a regression that waits trips it every time.
    assert!(
        took < budget / 2,
        "a session with nobody to ask sat out the deadline: {took:?}"
    );
    // Nothing was posed, so nothing is left open on a screen nobody has.
    assert!(open_of(&hub).is_empty());
}

/// A head that is attached and cannot decide is the same fact as no head, and it is found out
/// the same way - before the wait, not after it.
#[test]
fn a_question_to_a_head_that_cannot_decide_refuses_at_once() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    // A read-only connector: attached, and not somebody who may answer.
    hub.attach(
        "acp",
        "stranger",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
        0,
    );
    let budget = Duration::from_secs(30);
    let asker = HeadQuestioner::new(hub, answers).with_budget(budget);
    let started = std::time::Instant::now();
    let err = asker.ask(&a_question()).expect_err("nobody may answer");
    assert!(matches!(err, AskError::NoHead(_)), "{err:?}");
    // Half the budget: generous for the reason the sibling test above writes down.
    assert!(
        started.elapsed() < budget / 2,
        "the ask sat out a deadline for an answer nobody was allowed to give"
    );
}

/// A question nobody answers is `not_run`, and it is not a declining: a deadline is not a
/// decision.
#[test]
fn a_question_nobody_answers_is_unanswered_and_the_card_comes_down() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let _head = hub.attach("tui", "deadtrickster", Caps::default(), 0);
    // Short, because the point is the ending rather than the patience.
    let asker = HeadQuestioner::new(hub.clone(), answers).with_budget(Duration::from_millis(60));
    let err = asker.ask(&a_question()).expect_err("nobody answered");
    assert!(matches!(err, AskError::Expired(_)), "{err:?}");
    assert!(err.to_string().contains("still open"), "{err}");
    assert!(
        open_of(&hub).is_empty(),
        "an unanswered question was left on the head's screen"
    );
}

/// A card raised with no head attached is not refused: it waits for one, and a head that attaches
/// while it waits sees it (its snapshot carries the open card) and its answer runs the call.
#[test]
fn a_card_raised_with_no_head_waits_for_one_and_runs_when_it_answers() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let budget = Duration::from_secs(30);
    let adj = HeadAdjudicator::new(hub.clone(), answers.clone()).with_budget(budget);

    // The person arrives a second after the card is up: the delay is the thing under test, so it
    // is a sleep and not a wait on a fact.
    let late = hub.clone();
    let answerer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        let head = late.attach("tui", "alice", Caps::default(), 0);
        let open = late.snapshot().open_decisions;
        let Some(d) = open.first() else {
            return false;
        };
        let req_id = d.req_id.clone();
        late.submit(
            &head.head_id,
            "c1",
            0,
            letibot_sessionlog::hub::CommandKind::Answer {
                req_id,
                reply: Reply::Permission {
                    option_id: "allow_once".into(),
                    pattern: None,
                    note: None,
                    bounded: false,
                },
            },
        );
        true
    });

    let d = adj.decide(&request());
    assert!(
        answerer.join().unwrap(),
        "the head that attached during the wait was not handed the card: {d:?}"
    );
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(
        open_of(&hub).is_empty(),
        "the card came down with the answer"
    );
}

/// The other half of the rule: a head that never comes is the expiry, and the session is told the
/// card was waiting rather than that nothing was asked.
#[test]
fn a_card_raised_with_no_head_is_refused_at_its_expiry() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let budget = Duration::from_millis(60);
    let adj = HeadAdjudicator::new(hub.clone(), answers).with_budget(budget);
    let d = adj.decide(&request());
    assert_eq!(d.outcome, DecisionOutcome::Timeout, "{d:?}");
    assert!(d.basis.contains("no head that can answer"), "{}", d.basis);
    assert!(d.basis.contains("nothing ran"), "{}", d.basis);
    assert!(
        open_of(&hub).is_empty(),
        "the card is closed at the expiry, so no screen keeps a dead ask"
    );
    // What the session was told while it waited: a head is what is missing, and the wait has a
    // bound. The call is still `Proposed`, so `ToolProgress` is the only door onto it.
    let note = hub
        .retained()
        .iter()
        .find_map(|e| match &e.event {
            SessionEvent::ToolProgress { note, .. } => Some(note.clone()),
            _ => None,
        })
        .expect("waiting with no head is still a wait, and says so");
    assert!(note.contains("no head is attached yet"), "{note}");
    assert!(note.contains("nothing runs"), "{note}");
}

/// A read-only head is not somebody who can answer. It is not an instant refusal either: the card
/// waits out its expiry, because a head that CAN decide may attach in the meantime.
#[test]
fn a_head_that_cannot_decide_is_not_somebody_who_can_answer() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    hub.attach(
        "flowy",
        "room:general",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
        0,
    );
    let adj = HeadAdjudicator::new(hub.clone(), answers).with_budget(Duration::from_millis(60));
    let d = adj.decide(&request());
    assert_eq!(d.outcome, DecisionOutcome::Timeout, "{d:?}");
    assert!(d.basis.contains("no head that can answer"), "{}", d.basis);
    assert!(open_of(&hub).is_empty(), "the card is closed at the expiry");
}

/// Nobody answers: `Timeout`, which the gate routes to `on_timeout` and which becomes
/// `not_run`, never `denied` - and the decision comes off the screen.
#[test]
fn a_deadline_that_passes_is_nobody_deciding_and_closes_the_row() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    hub.attach("tui", "alice", Caps::default(), 0);
    let adj = HeadAdjudicator::new(hub.clone(), answers).with_budget(Duration::from_millis(30));
    let d = adj.decide(&request());
    assert_eq!(d.outcome, DecisionOutcome::Timeout, "{d:?}");
    assert!(d.basis.contains("not a denial"), "{}", d.basis);
    assert!(open_of(&hub).is_empty(), "the row is closed either way");
}

/// The yellow card says why it is yellow: posing an ask also publishes a progress note on the
/// call, naming the wait and the budget. The call is still `Proposed` at this point, so
/// `ToolProgress` is the one event a head applies to an open call of either state.
#[test]
fn an_open_ask_tells_the_card_why_it_waits() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    hub.attach("tui", "alice", Caps::default(), 0);
    let adj = HeadAdjudicator::new(hub.clone(), answers).with_budget(Duration::from_millis(30));
    let _ = adj.decide(&request());
    let note = hub
        .retained()
        .iter()
        .find_map(|e| match &e.event {
            SessionEvent::ToolProgress { note, .. } => Some(note.clone()),
            _ => None,
        })
        .expect("posing an ask published a note on the call");
    assert!(note.contains("waiting for you"), "{note}");
    assert!(note.contains("nothing runs"), "{note}");
}

// ------------------------------------------------- a subagent's card

/// The child every one of these tests is about: a real handle, a real task, and the root
/// whose head its card belongs on.
fn child_ask() -> SubagentAsk {
    SubagentAsk {
        handle: "s-sub-3".into(),
        task: "count the rows the store never reads".into(),
        root: "root".into(),
        ..Default::default()
    }
}

/// A child's ask is the root's card, named, and the answer comes back to the child.
#[test]
fn a_subagents_ask_lands_on_the_roots_card_and_the_answer_comes_back() {
    let root = Hub::new("root");
    let answers = Arc::new(Answers::new());
    root.set_answer_sink(answers.clone());
    let head = root.attach("tui", "deadtrickster", Caps::default(), 0);
    // The child's own session, with NOTHING installed on it: a head could attach there
    // and no card belongs there.
    let child = Hub::new("s-sub-3");

    let budget = Duration::from_secs(10);
    let adj = SubagentAdjudicator::new(
        child_ask(),
        Some(HeadAdjudicator::new(root.clone(), answers.clone()).with_budget(budget)),
    );
    let mut req = request();
    req.id = "adj-s-sub-3-0001".into();
    req.session_id = "s-sub-3".into();

    // The head's side, on its own thread - reading the card off the root and answering through
    // the root's head.
    let root2 = root.clone();
    let child2 = child.clone();
    let head_id = head.head_id.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let answerer = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            let open = root2.snapshot().open_decisions;
            if let Some(d) = open.first() {
                // Nothing was posted to the child: a card on a session nothing drives would
                // sit open for the life of the tree.
                assert!(
                    child2.snapshot().open_decisions.is_empty(),
                    "a subagent's ask was posted to the subagent's own session"
                );
                let seen = d.subagent.clone();
                root2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Permission {
                            option_id: "allow_once".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return seen;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        None
    });

    let d = adj.decide(&req);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let seen = answerer
        .join()
        .unwrap()
        .expect("the head never got a card to answer: {d:?}");

    // The card named the child, its task and the session it belongs to - the three facts that
    // stop it reading as the root's own call - and the child's gate got the answer.
    assert_eq!(seen, child_ask());
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(d.by.contains("deadtrickster"), "{}", d.by);
    // Answered on the root's queue, so the row is off the root's screen either way.
    assert!(open_of(&root).is_empty());
    assert!(open_of(&child).is_empty());
}

/// Nobody at the root to answer: the refusal is a fact, by name, at the expiry. It names the child,
/// the session its card belongs to, that no head attached there, and that the child should stop
/// and report rather than retry.
#[test]
fn a_subagents_ask_with_nobody_at_the_root_refuses_by_name() {
    let root = Hub::new("root");
    let answers = Arc::new(Answers::new());
    root.set_answer_sink(answers.clone());
    // A read-only head is not somebody who can answer - the sibling test above's premise, and
    // here it is the root's state, which is what the child has to be told about.
    root.attach(
        "flowy",
        "room:general",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
        0,
    );
    let child = Hub::new("s-sub-3");
    let adj = SubagentAdjudicator::new(
        child_ask(),
        Some(HeadAdjudicator::new(root.clone(), answers).with_budget(Duration::from_millis(60))),
    );
    let d = adj.decide(&request());
    assert_eq!(d.outcome, DecisionOutcome::Timeout, "{d:?}");
    // Which child, which session the card belongs to, that nobody was asked, and what to do about
    // it.
    for want in [
        "s-sub-3",
        "root",
        "nobody was asked",
        "STOP AND REPORT",
        "rather than retry",
    ] {
        assert!(d.basis.contains(want), "{want:?} is not in {:?}", d.basis);
    }
    // Nothing is left open once the ask is over.
    assert!(open_of(&root).is_empty());
    assert!(open_of(&child).is_empty());
}

/// A tree with no head-wired adjudicator at all, which is a different fact from a root whose
/// head is not attached right now - and the one the child can do nothing about.
#[test]
fn a_subagent_in_a_tree_with_no_head_adjudicator_refuses_by_name() {
    let adj = SubagentAdjudicator::new(child_ask(), None);
    // Never `none`: that prefix is the harness's own signal for *nobody reachable, refuse to
    // open a gated session*, and this adjudicator does have a decider - the inherited ruleset.
    assert!(!adj.describe().starts_with("none"), "{}", adj.describe());
    assert!(adj.describe().contains("s-sub-3"), "{}", adj.describe());
    assert!(adj.describe().contains("root"), "{}", adj.describe());

    let d = adj.decide(&request());
    assert_eq!(d.outcome, DecisionOutcome::Unavailable);
    assert!(d.by.starts_with("gate:no-head"), "{}", d.by);
    for want in [
        "s-sub-3",
        "root",
        "no head-wired adjudicator",
        "STOP AND REPORT",
        "rather than retry it",
    ] {
        assert!(d.basis.contains(want), "{want:?} is not in {:?}", d.basis);
    }
}

// ------------------------------------------------------------- escalation

/// A stand-in adjudicator that answers one of four ways, and counts how many times it was asked - the counter is what distinguishes *decided* from *consulted on the way past*.
struct Stub {
    kind: StubKind,
    name: &'static str,
    asked: std::sync::Mutex<usize>,
}

enum StubKind {
    /// The oracle's timeout: nobody decided.
    TimesOut,
    /// The oracle is down: also nobody decided.
    Unavailable,
    /// Somebody stopped the turn.
    Cancels,
    /// A verdict: the first option, allowed.
    Allows,
}

impl Stub {
    fn new(kind: StubKind, name: &'static str) -> Arc<Stub> {
        Arc::new(Stub {
            kind,
            name,
            asked: std::sync::Mutex::new(0),
        })
    }
    fn asks(&self) -> usize {
        *self.asked.lock().unwrap()
    }
}

impl Adjudicator for Stub {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        *self.asked.lock().unwrap() += 1;
        let (outcome, basis) = match self.kind {
            StubKind::TimesOut => (DecisionOutcome::Timeout, "the guard did not answer in time"),
            StubKind::Unavailable => (DecisionOutcome::Unavailable, "the guard is not reachable"),
            StubKind::Cancels => (DecisionOutcome::Cancelled, "the turn was stopped"),
            StubKind::Allows => (
                DecisionOutcome::Selected {
                    option_id: "allow_once".into(),
                },
                "the person allowed it",
            ),
        };
        AdjudicationDecision {
            request_id: req.id.clone(),
            outcome,
            by: self.name.into(),
            basis: basis.into(),
            latency_ms: 1,
            grant_at: None,
        }
    }
    fn describe(&self) -> String {
        self.name.into()
    }
}

/// An oracle timeout is a hand-off, not a refusal: the person is asked, and the record keeps
/// both facts - the person's decision and the reason they were asked.
#[test]
fn an_oracle_timeout_asks_the_person_instead_of_refusing() {
    let model = Stub::new(StubKind::TimesOut, "stub:model");
    let person = Stub::new(StubKind::Allows, "stub:person");
    let esc = EscalateOnTimeout::new(model.clone(), person.clone());
    let d = esc.decide(&request());
    assert_eq!(model.asks(), 1);
    assert_eq!(person.asks(), 1, "the person was asked");
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(d.by.contains("person"), "{}", d.by);
    assert!(d.basis.contains("the person allowed it"), "{}", d.basis);
    assert!(
        d.basis.contains("the guard did not answer in time"),
        "the record keeps why the person was asked: {}",
        d.basis
    );
}

/// An oracle that is down is the same nobody-decided as one that is slow, and escalates the
/// same way.
#[test]
fn an_oracle_that_cannot_answer_asks_too() {
    let model = Stub::new(StubKind::Unavailable, "stub:model");
    let person = Stub::new(StubKind::Allows, "stub:person");
    let esc = EscalateOnTimeout::new(model.clone(), person.clone());
    let d = esc.decide(&request());
    assert_eq!(person.asks(), 1, "the person was asked");
    assert!(
        matches!(d.outcome, DecisionOutcome::Selected { .. }),
        "{d:?}"
    );
}

/// A model that answers decides, and nobody else is asked.
#[test]
fn a_model_that_answers_decides_and_nobody_else_is_asked() {
    let model = Stub::new(StubKind::Allows, "stub:model");
    let person = Stub::new(StubKind::Allows, "stub:person");
    let esc = EscalateOnTimeout::new(model.clone(), person.clone());
    let d = esc.decide(&request());
    assert_eq!(model.asks(), 1);
    assert_eq!(person.asks(), 0, "the person was never asked");
    assert!(d.by.contains("model"), "{}", d.by);
}

/// A cancellation is somebody stopping the turn, and asking over them would be input arriving
/// from nowhere - the same rule the sink itself keeps.
#[test]
fn a_cancelled_decision_is_not_overridden_by_an_ask() {
    let model = Stub::new(StubKind::Cancels, "stub:model");
    let person = Stub::new(StubKind::Allows, "stub:person");
    let esc = EscalateOnTimeout::new(model.clone(), person.clone());
    let d = esc.decide(&request());
    assert_eq!(person.asks(), 0, "the person was never asked");
    assert_eq!(d.outcome, DecisionOutcome::Cancelled, "{d:?}");
}

/// Esc-Esc while a decision is open. The interrupt does not reach the worker - the worker is
/// the thread waiting - so it reaches the sink, and the wait ends as a cancellation rather than
/// sitting out five minutes.
#[test]
fn an_interrupt_ends_a_wait_the_worker_could_not_have_drained() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "alice", Caps::default(), 0);
    let budget = Duration::from_secs(60);
    let adj = HeadAdjudicator::new(hub.clone(), answers).with_budget(budget);

    let hub2 = hub.clone();
    let head_id = head.head_id.clone();
    // The same rule as the answerer above: no deadline of its own. It stops when the
    // adjudicator it is racing has returned.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let interrupter = std::thread::spawn(move || {
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            if !hub2.snapshot().open_decisions.is_empty() {
                hub2.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Interrupt {
                        reason: "operator pressed esc twice".into(),
                        by: letibot_sessionlog::stop::StopCause::Person,
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });

    let started = Instant::now();
    let d = adj.decide(&request());
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let interrupted = interrupter.join().unwrap();
    assert!(interrupted, "nothing was ever open to interrupt: {d:?}");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "it waited out the budget"
    );
    assert_eq!(d.outcome, DecisionOutcome::Cancelled, "{d:?}");
    assert!(d.basis.contains("esc twice"), "{}", d.basis);
}

/// An answer for a request nobody is waiting on is dropped, not held: a late allow applied to a
/// call the gate has already reported as `not_run` would be the worst outcome available.
#[test]
fn an_answer_with_nothing_waiting_settles_nothing() {
    let answers = Answers::new();
    assert!(!answers.answer(
        "adj-nope",
        "alice",
        &Reply::Permission {
            option_id: "allow_once".into(),
            pattern: None,
            note: None,
            bounded: false,
        }
    ));
}

/// The corpus wants the bytes a decider was shown, verbatim, not a later reconstruction - and
/// that is not only about the model: an operator's override is a labelled example of the same
/// shape.
#[test]
fn what_the_person_was_shown_is_recorded_verbatim() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    hub.attach("tui", "alice", Caps::default(), 0);
    let adj = HeadAdjudicator::new(hub.clone(), answers).with_budget(Duration::from_millis(20));
    assert!(adj.last_brief().is_none(), "nothing has been shown yet");
    let req = request();
    adj.decide(&req);
    assert_eq!(adj.last_brief().as_deref(), Some(req.brief().as_str()));
}

/// The decider is read, not guessed: `close` must not derive the kind from the outcome, or a
/// head draws `by human human:dead` and an oracle's own admission draws `by human` over a model
/// id.
#[test]
fn a_decider_is_split_into_its_kind_and_its_identity() {
    for (by, kind, identity) in [
        ("human:dead", "human", "dead"),
        ("model:qwen-3.8-27b", "model", "qwen-3.8-27b"),
        ("boundary:flow", "boundary", "flow"),
        ("gate:timeout", "gate", "timeout"),
    ] {
        let d = split_decider(by);
        assert_eq!(d.kind, kind, "{by}");
        assert_eq!(d.identity, identity, "{by}");
    }
    // No colon: all kind, no identity - and the head renders the kind alone rather than a name
    // that is not there.
    let d = split_decider("subagent");
    assert_eq!(d.kind, "subagent");
    assert!(d.identity.is_empty());
}

/// An oracle that decided alone is reported as a model, not as a person. The outcome is
/// `Selected` either way, which is exactly why the outcome cannot be what names the decider.
#[test]
fn an_oracle_that_selected_is_not_reported_as_a_human() {
    let req = request();
    let d = AdjudicationDecision {
        request_id: req.id.clone(),
        outcome: DecisionOutcome::Selected {
            option_id: "allow_once".into(),
        },
        by: "model:glm-5.3-flash".into(),
        basis: "the operator asked for this in the same turn".into(),
        latency_ms: 40,
        grant_at: None,
    };
    match close(&req, &d) {
        SessionEvent::DecisionAnswered { by, .. } => {
            assert_eq!(by.kind, "model");
            assert_eq!(by.identity, "glm-5.3-flash");
        }
        other => panic!("{other:?}"),
    }
}

/// An answer that arrives before the wait starts is not lost. `ask` creates the slot
/// publishes the question, and only then calls `wait`.
#[test]
fn an_answer_that_lands_before_the_wait_begins_is_still_the_answer() {
    let answers = Answers::new();
    // What `ask` does before it publishes.
    answers.lock().insert("adj-race".to_string(), Slot::Waiting);
    // The head, faster than the thread that is about to wait.
    assert!(answers.answer(
        "adj-race",
        "deadtrickster",
        &Reply::Permission {
            option_id: "allow_once".into(),
            pattern: None,
            note: None,
            bounded: false,
        },
    ));
    // And now the wait begins. It must find the answer, not overwrite it. No clock: nobody
    // else can answer `adj-race`, so `Answered` here can only be the answer placed above, read
    // without waiting
    match answers.wait("adj-race", Duration::from_secs(10)) {
        Waited::Answered { reply, by } => {
            assert_eq!(by, "deadtrickster");
            assert!(matches!(
                reply,
                Reply::Permission { ref option_id, .. } if option_id == "allow_once"
            ));
        }
        Waited::TimedOut => panic!("the answer was overwritten and the wait timed out"),
        Waited::Cancelled { why } => panic!("cancelled instead of answered: {why}"),
    }
}

/// A late answer meets the waiter's own refusal: the sink takes no answer to an expired
/// ask, it has the expiry on record - when, and the decision the model got, word for word - and
/// the hub hands that sentence to the head instead of *no such open decision*.
#[test]
fn a_late_answer_is_refused_as_expired_with_the_decision_the_model_got() {
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let head = hub.attach("tui", "alice", Caps::default(), 0);
    let adj =
        HeadAdjudicator::new(hub.clone(), answers.clone()).with_budget(Duration::from_millis(30));
    let d = adj.decide(&request());
    assert_eq!(d.outcome, DecisionOutcome::Timeout, "{d:?}");
    let late = Reply::Permission {
        option_id: "allow_once".into(),
        pattern: None,
        note: None,
        bounded: false,
    };
    assert!(
        !answers.answer("adj-1", "alice", &late),
        "an answer to an expired ask reaches nobody: the call already ended"
    );
    let said = answers.expired("adj-1").expect("the expiry is on record");
    assert!(said.starts_with(REJECT_EXPIRED_DECISION), "{said}");
    assert!(said.contains("expired at"), "{said}");
    assert!(
        said.contains(&d.basis),
        "the late answerer reads the decision the model got: {said}"
    );
    assert!(
        answers.expired("adj-never").is_none(),
        "an id nothing here waited on has no expiry to report"
    );
    let f = hub.submit(
        &head.head_id,
        "c1",
        0,
        letibot_sessionlog::hub::CommandKind::Answer {
            req_id: "adj-1".into(),
            reply: late,
        },
    );
    assert!(
        matches!(&f, ServerFrame::Rejected { reason, .. } if reason == &said),
        "{f:?}"
    );
    assert_eq!(
        hub.snapshot().settled_decisions.len(),
        1,
        "a refused late answer settles nothing a second time"
    );
}

/// The record is bounded: past [`EXPIRED_KEEP`] the oldest expiry is forgotten with its slot.
#[test]
fn the_expired_records_are_bounded() {
    let answers = Answers::new();
    for i in 0..(EXPIRED_KEEP + 5) {
        answers.expire(&format!("adj-{i}"), 1_000 + i as u64, "nobody answered");
    }
    assert!(answers.expired("adj-0").is_none(), "the oldest went");
    assert!(answers.expired("adj-4").is_none());
    assert!(
        answers
            .expired(&format!("adj-{}", EXPIRED_KEEP + 4))
            .is_some(),
        "the newest EXPIRED_KEEP stay"
    );
    assert!(answers.lock().len() == EXPIRED_KEEP);
}

// ---- a question's default, taken at the deadline and written down ---------------------

/// A directory of its own per call, removed when the test ends.
struct Dir(std::path::PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dir(tag: &str) -> Dir {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-auto-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

fn git_in(d: &std::path::Path, args: &[&str]) {
    let out = letibot_tools::testing::git(d)
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// Make `d` a directory no enclosing repository can claim. `auto_decision` finds its
/// repository with `git rev-parse --show-toplevel`, which walks up, so a scratch dir under
/// a checkout would have the log written at that checkout's root.
fn not_in_any_repository(d: &std::path::Path) {
    std::fs::write(
        d.join(".git"),
        "gitdir: /nonexistent/letibot-test-barrier\n",
    )
    .unwrap();
    let found = letibot_tools::testing::git(d)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .expect("git");
    assert!(
        !found.status.success(),
        "{} is still inside a repository: {}",
        d.display(),
        String::from_utf8_lossy(&found.stdout)
    );
}

fn with_default() -> Question {
    Question {
        default: Some(1),
        timeout: Some(Duration::from_millis(60)),
        ..a_question()
    }
}

/// In a repository the default is logged in `AUTO-DECISIONS.md`, naming the commit, the options
/// and the answer - and the sentence returned names the file too.
#[test]
fn a_default_taken_in_a_repository_is_logged_with_its_commit() {
    let d = dir("repo");
    git_in(&d.0, &["init", "-q"]);
    letibot_tools::testing::repo_config(&d.0);
    git_in(&d.0, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let out = letibot_tools::testing::git(&d.0)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .unwrap();
    let commit = String::from_utf8_lossy(&out.stdout).trim().to_string();

    let said = auto_decision(&d.0, "s-1", &with_default(), Duration::from_secs(300), 0);
    let file = std::fs::read_to_string(d.0.join("AUTO-DECISIONS.md")).expect("the log");
    for needle in [
        commit.as_str(),
        "which database should the migration target?",
        "  - postgres\n",
        "  - sqlite ← taken",
        "default taken: sqlite",
        "s-1",
    ] {
        assert!(file.contains(needle), "{needle:?} missing from:\n{file}");
    }
    assert!(said.contains("AUTO-DECISIONS.md"), "{said}");
    assert!(said.contains(&commit), "{said}");
    // Never committed: the repository's `.gitignore` names it, so git sees only that line.
    let status = letibot_tools::testing::git(&d.0)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&status.stdout),
        "?? .gitignore\n",
        "the log is ignored"
    );

    // A second one appends, under the one heading.
    auto_decision(&d.0, "s-1", &with_default(), Duration::from_secs(300), 1);
    let file = std::fs::read_to_string(d.0.join("AUTO-DECISIONS.md")).unwrap();
    assert_eq!(file.matches("# Auto-decisions").count(), 1, "{file}");
    assert_eq!(file.matches("default taken:").count(), 2, "{file}");
    let ignore = std::fs::read_to_string(d.0.join(".gitignore")).unwrap();
    assert_eq!(ignore, "/AUTO-DECISIONS.md\n", "added once");
}

/// Outside a repository there is no file - the session above several repositories - and the
/// sentence is the record.
#[test]
fn a_default_taken_outside_a_repository_is_a_note_and_no_file() {
    let d = dir("norepo");
    not_in_any_repository(&d.0);
    let said = auto_decision(&d.0, "s-1", &with_default(), Duration::from_secs(300), 0);
    assert!(!d.0.join("AUTO-DECISIONS.md").exists());
    assert!(said.contains("\"sqlite\" was taken"), "{said}");
    assert!(said.contains("not a repository"), "{said}");
}

/// End to end at the daemon: the card shows the default, the deadline passes, the questioner
/// says it expired (not cancelled), and taking the default publishes the note.
#[test]
fn a_question_with_a_default_expires_and_its_default_is_noted() {
    // Its own repository, so the note it logs lands HERE and never in whatever repository
    // the temp dir happens to sit in - see `not_in_any_repository`.
    let d = dir("e2e");
    git_in(&d.0, &["init", "-q"]);
    letibot_tools::testing::repo_config(&d.0);
    let hub = Hub::new("s");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let _head = hub.attach("tui", "deadtrickster", Caps::default(), 0);
    let asker = HeadQuestioner::new(hub.clone(), answers).with_workspace(d.0.clone());
    let q = with_default();
    let err = asker.ask(&q).expect_err("nobody answered");
    assert!(matches!(err, AskError::Expired(_)), "{err:?}");
    let said = asker
        .defaulted(&q, Duration::from_secs(60))
        .expect("a workspace to log in");
    assert!(said.contains("sqlite"), "{said}");
    assert!(
        d.0.join("AUTO-DECISIONS.md").is_file(),
        "the note is logged in the session's own repository"
    );
    let w = hub.snapshot().warnings;
    assert!(
        w.iter()
            .any(|w| w.code == "auto_decision" && w.detail == said),
        "{w:?}"
    );
}

/// The card says which choice is the default and what the deadline does.
#[test]
fn a_question_card_names_its_default() {
    let e = pose_question("q1", &with_default(), 0);
    let SessionEvent::DecisionRequested {
        choices, because, ..
    } = e
    else {
        panic!("{e:?}")
    };
    assert_eq!(
        choices,
        vec!["postgres".to_string(), "sqlite (default)".into()]
    );
    assert!(because.contains("the default is taken"), "{because}");
}

/// The diff the gate worked out rides the card's event as it was handed over, so a head draws
/// the change it is asked about and not a re-derivation of it.
#[test]
fn the_card_carries_the_diff_the_gate_was_handed() {
    let mut req = request();
    req.preview = vec![letibot_transcript::ToolEditExcerpt {
        path: "src/main.rs".into(),
        created: true,
        before_start: 1,
        after_start: 1,
        before_lines: 0,
        after_lines: 1,
        truncated: false,
        before: String::new(),
        after: "fn main() {}".into(),
        note: String::new(),
    }];
    let SessionEvent::DecisionRequested { edits, .. } = pose(&req, 0, None) else {
        panic!("not a card");
    };
    assert_eq!(edits, req.preview);
}

/// Every option kind and every timeout reaches the head as its own word, since the card is drawn
/// from the wire. Spelled out per variant, so a kind added later cannot slip past on a wildcard.
#[test]
fn every_option_kind_and_timeout_has_its_own_wire_twin() {
    use letibot_tools::adjudicate::{DecisionOption, OptionKind as ToolKind};
    let mut seen = std::collections::BTreeSet::new();
    for (i, kind) in [
        ToolKind::AllowOnce,
        ToolKind::AllowSession,
        ToolKind::AllowAlways,
        ToolKind::Deny,
        ToolKind::DenyAndTell,
    ]
    .into_iter()
    .enumerate()
    {
        let wired = wire_option(&DecisionOption {
            id: format!("k{i}"),
            label: format!("label {i}"),
            kind,
        });
        assert_eq!(wired.option_id, format!("k{i}"), "{kind:?}");
        assert_eq!(wired.label, format!("label {i}"), "{kind:?}");
        assert!(
            seen.insert(format!("{:?}", wired.kind)),
            "two option kinds share the wire word {:?}",
            wired.kind
        );
    }
    assert_eq!(seen.len(), 5, "every kind has one word of its own");

    let timeouts = [
        (
            OnTimeout::Deny,
            WireOnTimeout::Deny,
            "a card that times out into Allow runs a call nobody answered for",
        ),
        (OnTimeout::Allow, WireOnTimeout::Allow, "allow is allow"),
        (
            OnTimeout::AgentDecides,
            WireOnTimeout::Ask,
            "the head's Ask is this build's AgentDecides",
        ),
    ];
    for (timeout, wire, why) in timeouts {
        assert_eq!(wire_timeout(timeout), wire, "{why}");
    }
}

/// A card raised by a session whose own hub has no head reaches the heads attached to THIS
/// daemon's other sessions - the operator's design, a leticode session is its project's head -
/// and that head's answer settles the asking session's call.
#[test]
fn a_card_reaches_a_head_attached_to_another_session_of_the_daemon() {
    // The daemon's list, as `Parts::hubs` holds it.
    let hubs: Arc<std::sync::Mutex<Vec<std::sync::Weak<Hub>>>> = Default::default();
    // The asking session: no head.
    let asker = Hub::new("s-main");
    asker.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&asker));
    // The session the operator's head is actually showing.
    let sibling = Hub::new("s-shadow");
    sibling.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&sibling));
    let head = sibling.attach("tui", "deadtrickster", Caps::default(), 0);
    // One answer path for the daemon, as `open.rs` installs it once.
    let answers = Arc::new(Answers::new());
    asker.set_answer_sink(answers.clone());
    sibling.set_answer_sink(answers.clone());

    let budget = Duration::from_secs(10);
    let adj = HeadAdjudicator::new(asker.clone(), answers.clone()).with_budget(budget);
    let req = request();

    let shown = sibling.clone();
    let head_id = head.head_id.clone();
    let answerer = std::thread::spawn(move || {
        loop {
            // The card is on the SIBLING's screen, posted as a relay: its answer goes to the asker's
            // sink, which is where the blocked call is waiting.
            let open = shown.snapshot().open_decisions;
            if let Some(d) = open.first() {
                let req_id = d.req_id.clone();
                shown.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id,
                        reply: Reply::Permission {
                            option_id: "allow_once".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    let d = adj.decide(&req);
    assert!(
        answerer.join().unwrap(),
        "the sibling's head never saw the card: {d:?}"
    );
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(
        sibling.snapshot().open_decisions.is_empty(),
        "the card is taken off the sibling's screen once the ask is over"
    );
}

/// A bridge holds a `remote` head on every session it started, and that head speaks for its own
/// session alone: a card of a headless sibling is not relayed there, or the bridge files it as the
/// sibling's ask.
#[test]
fn a_card_is_not_relayed_to_a_bridge_head_on_another_session() {
    let hubs: Arc<std::sync::Mutex<Vec<std::sync::Weak<Hub>>>> = Default::default();
    let asker = Hub::new("s-asker");
    asker.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&asker));
    let sibling = Hub::new("s-held");
    sibling.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&sibling));
    let _bridge = sibling.attach("remote", "letibot-mcp", Caps::default(), 0);
    let answers = Arc::new(Answers::new());
    asker.set_answer_sink(answers.clone());
    sibling.set_answer_sink(answers.clone());

    let adj = HeadAdjudicator::new(asker.clone(), answers.clone())
        .with_budget(Duration::from_millis(1500));
    let req = request();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (watched, stop) = (sibling.clone(), done.clone());
    let watcher = std::thread::spawn(move || {
        let mut seen = Vec::new();
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            for d in watched.snapshot().open_decisions {
                if !seen.contains(&d.req_id) {
                    seen.push(d.req_id);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        seen
    });
    let d = adj.decide(&req);
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let seen = watcher.join().unwrap();
    assert!(
        seen.is_empty(),
        "the sibling's bridge head was shown the asker's card {seen:?}: {d:?}"
    );
}

/// The same, one moment later: no head anywhere when the card was raised, and the person arrives at
/// a SIBLING session while the card waits. Nothing tells the waiter that another session gained a
/// head, so the card has to be looked at again and relayed there.
#[test]
fn a_card_waiting_with_no_head_reaches_one_that_attaches_to_a_sibling_later() {
    let hubs: Arc<std::sync::Mutex<Vec<std::sync::Weak<Hub>>>> = Default::default();
    let asker = Hub::new("s-main");
    asker.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&asker));
    let sibling = Hub::new("s-shadow");
    sibling.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&sibling));
    let answers = Arc::new(Answers::new());
    asker.set_answer_sink(answers.clone());
    sibling.set_answer_sink(answers.clone());

    let adj =
        HeadAdjudicator::new(asker.clone(), answers.clone()).with_budget(Duration::from_secs(30));

    // The person, arriving late. The card is up before they attach, so this is the no-head wait and
    // not the sibling test above.
    let shown = sibling.clone();
    let waiting = asker.clone();
    let person = std::thread::spawn(move || {
        if !crate::testing::wait_until(crate::testing::PATIENCE, || {
            !waiting.snapshot().open_decisions.is_empty()
        }) {
            return false;
        }
        let head = shown.attach("tui", "deadtrickster", Caps::default(), 0);
        if !crate::testing::wait_until(crate::testing::PATIENCE, || {
            !shown.snapshot().open_decisions.is_empty()
        }) {
            return false;
        }
        let open = shown.snapshot().open_decisions;
        let Some(d) = open.first() else {
            return false;
        };
        shown.submit(
            &head.head_id,
            "c1",
            0,
            letibot_sessionlog::hub::CommandKind::Answer {
                req_id: d.req_id.clone(),
                reply: Reply::Permission {
                    option_id: "allow_once".into(),
                    pattern: None,
                    note: None,
                    bounded: false,
                },
            },
        );
        true
    });

    let d = adj.decide(&request());
    assert!(
        person.join().unwrap(),
        "the card waiting for a head never reached the sibling's: {d:?}"
    );
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(
        sibling.snapshot().open_decisions.is_empty(),
        "and it comes off that screen when the ask is over"
    );
}

/// The card is shown on EVERY head the daemon has, so it must come down on every one of
/// them once the ask is settled - not only on the head the answer was given through.
#[test]
fn an_answer_on_one_head_takes_the_card_off_every_head() {
    let hubs: Arc<std::sync::Mutex<Vec<std::sync::Weak<Hub>>>> = Default::default();
    // The asking session: no head.
    let asker = Hub::new("s-main");
    asker.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&asker));
    // Two sessions whose heads are looking at the card.
    let one = Hub::new("s-one");
    one.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&one));
    let two = Hub::new("s-two");
    two.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&two));
    let head_one = one.attach("tui", "operator", Caps::default(), 0).head_id;
    two.attach("tui", "other", Caps::default(), 0);
    let answers = Arc::new(Answers::new());
    asker.set_answer_sink(answers.clone());
    one.set_answer_sink(answers.clone());
    two.set_answer_sink(answers.clone());

    let adj =
        HeadAdjudicator::new(asker.clone(), answers.clone()).with_budget(Duration::from_secs(10));
    let req = request();

    // The answerer waits until the card is on BOTH screens, then answers from one of them.
    let shown = one.clone();
    let also = two.clone();
    let head_id = head_one.clone();
    let answerer = std::thread::spawn(move || {
        for _ in 0..2000 {
            if !shown.snapshot().open_decisions.is_empty()
                && !also.snapshot().open_decisions.is_empty()
            {
                let req_id = shown.snapshot().open_decisions[0].req_id.clone();
                shown.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id,
                        reply: Reply::Permission {
                            option_id: "allow_once".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });

    let d = adj.decide(&req);
    assert!(
        answerer.join().unwrap(),
        "the card never reached both screens: {d:?}"
    );
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    // Give the settle a moment to reach the head that did NOT answer: the close is published
    // after the answer is taken, and the other screen must not keep a settled card.
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || two
            .snapshot()
            .open_decisions
            .is_empty()),
        "the head that did not answer still shows the settled card: {:?}",
        two.snapshot().open_decisions
    );
    assert!(one.snapshot().open_decisions.is_empty());
    assert!(asker.snapshot().open_decisions.is_empty());
}

/// The same, through the seat's door: an escalation to the main session (the route a
/// `leticode_answer` takes) with two heads on main - one answers, both come down.
#[test]
fn an_escalated_answer_on_one_head_takes_the_card_off_every_head() {
    let main = Hub::new("s-main");
    let head_one = main
        .attach(
            "tui",
            "operator",
            Caps {
                can_decide: true,
                ..Caps::default()
            },
            0,
        )
        .head_id;
    main.attach(
        "tui",
        "other",
        Caps {
            can_decide: true,
            ..Caps::default()
        },
        0,
    );
    let asker = Hub::new("s-gatekeeper");
    let answers = Arc::new(Answers::new());
    asker.set_answer_sink(answers.clone());
    let set = letibot_sessionlog::pending_asks::PendingAsks::new();
    set.set_main(&main);
    asker.set_escalation(set.clone());

    let adj =
        HeadAdjudicator::new(asker.clone(), answers.clone()).with_budget(Duration::from_secs(10));
    let req = request();

    let shown = main.clone();
    let head_id = head_one.clone();
    let answerer = std::thread::spawn(move || {
        for _ in 0..2000 {
            if let Some(d) = shown.snapshot().open_decisions.first() {
                shown.submit(
                    &head_id,
                    "c1",
                    0,
                    letibot_sessionlog::hub::CommandKind::Answer {
                        req_id: d.req_id.clone(),
                        reply: Reply::Permission {
                            option_id: "allow_once".into(),
                            pattern: None,
                            note: None,
                            bounded: false,
                        },
                    },
                );
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    });

    let d = adj.decide(&req);
    assert!(
        answerer.join().unwrap(),
        "the card never reached main: {d:?}"
    );
    assert_eq!(
        d.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{d:?}"
    );
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || main
            .snapshot()
            .open_decisions
            .is_empty()),
        "a settled card is still on main's screens: {:?}",
        main.snapshot().open_decisions
    );
    assert!(asker.snapshot().open_decisions.is_empty());
}

/// Expiry comes down everywhere too: nobody answered, the budget passed, and the card is off
/// every screen it was shown on.
#[test]
fn an_expired_ask_comes_down_on_every_head() {
    let hubs: Arc<std::sync::Mutex<Vec<std::sync::Weak<Hub>>>> = Default::default();
    let asker = Hub::new("s-main");
    asker.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&asker));
    let one = Hub::new("s-one");
    one.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&one));
    let two = Hub::new("s-two");
    two.share_peers(hubs.clone());
    hubs.lock().unwrap().push(Arc::downgrade(&two));
    one.attach("tui", "operator", Caps::default(), 0);
    two.attach("tui", "other", Caps::default(), 0);
    let answers = Arc::new(Answers::new());
    asker.set_answer_sink(answers.clone());
    one.set_answer_sink(answers.clone());
    two.set_answer_sink(answers.clone());

    let adj = HeadAdjudicator::new(asker.clone(), answers.clone())
        .with_budget(Duration::from_millis(120));
    let d = adj.decide(&request());
    assert!(matches!(d.outcome, DecisionOutcome::Timeout), "{d:?}");
    for (name, hub) in [("asker", &asker), ("one", &one), ("two", &two)] {
        assert!(
            crate::testing::wait_until(crate::testing::PATIENCE, || hub
                .snapshot()
                .open_decisions
                .is_empty()),
            "the expired card is still on {name}'s screen: {:?}",
            hub.snapshot().open_decisions
        );
    }
}

/// The settle that reaches an ask already settled: the card must not come back and the late answer
/// must be refused, not laid over the one that settled the ask.
#[test]
fn a_late_answer_to_an_already_answered_ask_is_refused() {
    let answers = Answers::new();
    answers.pose_slot_for_test("adj-late-1");

    let first = Reply::Permission {
        option_id: "allow_once".into(),
        pattern: None,
        note: None,
        bounded: false,
    };
    assert!(answers.answer("adj-late-1", "alice", &first));

    // A second answer - the one still in flight on the head that had not seen the close yet - is
    // refused. Accepting it would overwrite the first answer and grant twice.
    let second = Reply::Permission {
        option_id: "allow_always".into(),
        pattern: None,
        note: None,
        bounded: false,
    };
    assert!(
        !answers.answer("adj-late-1", "bob", &second),
        "a late answer was accepted over the one that settled the ask"
    );

    // The refusal an `expired` lookup hands that head says the ask is settled, prefixed so the TUI
    // reads it as "decision gone" and does not put the card back.
    let saying = answers
        .expired("adj-late-1")
        .expect("a settled slot must still carry its saying");
    assert!(
        saying.contains("already answered"),
        "the refusal does not say the ask was answered: {saying:?}"
    );
}
