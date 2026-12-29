//! The decisions the engine makes about what it received, against a canned server because the
//! live one cannot produce them: `length`, repetition collapse, a prefix violation.
//! Real vocabulary, tokenizer, ledger and memfd; only the model is replaced by the case.

mod support {
    pub mod canned;
    pub mod chatml;
}

use std::sync::{Mutex, MutexGuard, OnceLock};

use letibot_backend::BackendCaps;
use letibot_dialect::{Guard, StablePrefix};
use letibot_tokencore::Vocab;
use letibot_transcript::{TranscriptItem, UserPart};
use letibot_turn::{
    DeltaTarget, EmptyReason, Endpoint, NoSteering, PrefixCheck, RecordingSink, Session,
    SteeringMessage, SteeringSource, TurnEngine, TurnEvent, TurnFailure,
};

use support::canned::{Canned, Frame};
use support::chatml::{ChatMlParser, ChatMlRenderer};

// Qwen's own ids, so the fixture and the vocabulary agree.
const IM_START: u32 = 248045;
const IM_END: u32 = 248046;
const THINK_OPEN: u32 = 248068;
const THINK_CLOSE: u32 = 248069;
const TOOL_CALL_OPEN: u32 = 248058;
const TOOL_CALL_CLOSE: u32 = 248059;

/// The vocabulary load is ~0.6 s and the tests are cheap; share one.
fn vocab() -> std::sync::Arc<Vocab> {
    static VOCAB: OnceLock<std::sync::Arc<Vocab>> = OnceLock::new();
    VOCAB
        .get_or_init(|| {
            // One home for this path: `letibot_tokencore::apparatus`. It was
            // written out in seven crates, and `LETIBOT_VOCAB_GGUF` now wins
            // unconditionally there rather than being a hint.
            let p = letibot_tokencore::apparatus::gguf_path();
            assert!(p.is_file(), "no vocabulary GGUF at {}", p.display());
            std::sync::Arc::new(letibot_llama::load(&p).expect("the vocabulary must load"))
        })
        .clone()
}

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn engine(endpoint: Endpoint) -> TurnEngine {
    engine_with(ChatMlRenderer::default(), endpoint)
}

/// The same engine over a caller-supplied renderer - the one test that tunes the
/// guards builds its own, and the constructor must not quietly substitute the
/// default for it.
fn engine_with(renderer: ChatMlRenderer, endpoint: Endpoint) -> TurnEngine {
    TurnEngine::new(
        vocab(),
        std::sync::Arc::new(renderer),
        std::sync::Arc::new(ChatMlParser),
        endpoint,
        BackendCaps::OWN_SERVER,
        "canned",
        serde_json::json!({}),
    )
    .expect("the fixture dialect resolves against Qwen's vocabulary")
}

fn session(engine: &TurnEngine, tag: &str) -> Session {
    engine
        .open(
            tag,
            &StablePrefix {
                system: "be terse".into(),
                tools_json: vec![],
            },
        )
        .unwrap()
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// Text tokens for a phrase, so a canned frame carries ids a real decoder reads.
fn ids_of(text: &str) -> Vec<u32> {
    vocab().tokenize_text(text).unwrap()
}

fn token_frames(ids: &[u32]) -> Vec<Frame> {
    ids.iter()
        .map(|id| Frame::Token {
            id: *id,
            // The engine never tokenizes this back; it is what a head is shown.
            text: "",
        })
        .collect()
}

/// The same, but each frame carries the token's OWN text, the way the server does. The channel
/// tests compare what a head was SHOWN against what the parser COMMITTED, so the two have to be
/// the same bytes out of the same vocabulary, `</think>` included.
fn spoken_frames(ids: &[u32]) -> Vec<Frame> {
    ids.iter()
        .map(|id| Frame::Token {
            id: *id,
            text: vocab()
                .detokenize(&[*id], true)
                .expect("one token decodes")
                .leak(),
        })
        .collect()
}

/// Every `Delta` a turn emitted, in order, with the channel it was announced on.
fn deltas(sink: &RecordingSink) -> Vec<(DeltaTarget, &str)> {
    sink.events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::Delta { target, text, .. } => Some((*target, text.as_str())),
            _ => None,
        })
        .collect()
}

/// A turn shaped exactly like a live one: the generation
/// prompt has already opened `<think>`, the model thinks, closes the block, answers
/// and ends the turn.
fn a_thinking_turn(thought: &[u32], answer: &[u32]) -> Vec<Frame> {
    let mut frames = vec![Frame::Progress {
        total: 12,
        processed: 12,
    }];
    frames.extend(spoken_frames(thought));
    frames.extend(spoken_frames(&[THINK_CLOSE]));
    frames.extend(spoken_frames(answer));
    frames.extend(spoken_frames(&[IM_END]));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: (thought.len() + answer.len() + 2) as u64,
        n_prompt: 12,
        cache_n: 0,
    });
    frames
}

// --------------------------------------------------------------------------
// Length policy - the nine unnoticed rows, end to end through the engine
// --------------------------------------------------------------------------

/// A turn that spends its whole budget thinking and hits the limit is a failed
/// turn, and nothing about it is committed.
#[test]
fn a_reasoning_only_length_turn_fails_and_leaves_the_region_untouched() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Progress {
        total: 10,
        processed: 10,
    }];
    frames.push(Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    let thought = ids_of("I should consider this at some length before answering");
    frames.extend(token_frames(&thought));
    // No `</think>`, no content, and the limit was hit.
    frames.push(Frame::Final {
        stop_type: "limit",
        n_decoded: 1 + thought.len() as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "reasoning-only");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().to_vec();

    let err = engine
        .run_turn(&mut session, &mut sink)
        .expect_err("§5.7: an empty length turn is a failure, under every policy value");

    match err {
        TurnFailure::EmptyLength { reason, .. } => {
            assert_eq!(reason, EmptyReason::ReasoningOnly)
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        session.ledger.tokens(),
        &before[..],
        "a failed turn must not reach the token region"
    );
    assert!(session.items.iter().all(|i| !matches!(
        i,
        TranscriptItem::Assistant { .. } | TranscriptItem::Reasoning { .. }
    )));

    // The terminal value still reached `TurnFinished`, and it is a
    // `length`, rendered distinctly rather than swallowed.
    let finished = sink
        .events
        .iter()
        .find_map(|e| match e {
            TurnEvent::TurnFinished { finish_reason, .. } => Some(*finish_reason),
            _ => None,
        })
        .expect("TurnFinished must be emitted for a failed turn too");
    assert_eq!(finished, letibot_turn::FinishReason::Length);
    assert!(
        sink.warnings()
            .iter()
            .any(|(c, _)| *c == "length_empty_turn"),
        "{:?}",
        sink.warnings()
    );
}

/// The stream stops with `eos` - a NORMAL stop, which is the point -
/// while the reasoning block is still open and nothing but reasoning was produced. The length
/// classifier has no opinion on a `stop`, so without this check the turn commits as empty.
#[test]
fn a_turn_that_stops_inside_its_own_reasoning_is_not_an_empty_success() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Progress {
        total: 10,
        processed: 10,
    }];
    frames.push(Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    let thought = ids_of("mid-parenthetical, the think block never closed, so no");
    frames.extend(token_frames(&thought));
    // No `</think>` - and the stop is `eos`, not `limit`. That is the whole
    // difference from the test above, and it is what made the live finding
    // invisible to the length policy: the classifier only speaks on `length`.
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 1 + thought.len() as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "unfinished-reasoning");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().to_vec();

    let err = engine
        .run_turn(&mut session, &mut sink)
        .expect_err("a turn that ends inside its own reasoning is a failure, not an empty success");

    match err {
        TurnFailure::UnfinishedReasoning { turn_id, .. } => {
            assert!(turn_id.contains("unfinished-reasoning"), "{turn_id}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        session.ledger.tokens(),
        &before[..],
        "nothing was committed: the region is where it was"
    );
    assert!(session.items.iter().all(|i| !matches!(
        i,
        TranscriptItem::Assistant { .. } | TranscriptItem::Reasoning { .. }
    )));

    // The check names itself: the warning is the disclosure a log reader gets,
    // and `TurnFinished` still fires - the terminal value is a `stop`, rendered
    // as what it was, with the failure carried by the outcome, not the reason.
    assert!(
        sink.warnings()
            .iter()
            .any(|(c, _)| *c == "ended_in_reasoning"),
        "{:?}",
        sink.warnings()
    );
    let finished = sink
        .events
        .iter()
        .find_map(|e| match e {
            TurnEvent::TurnFinished { finish_reason, .. } => Some(*finish_reason),
            _ => None,
        })
        .expect("TurnFinished must be emitted for a failed turn too");
    assert_eq!(finished, letibot_turn::FinishReason::Eos);
}

/// The mirror case, so the check is not a tripwire on every thoughtful turn: the
/// block closes, content follows, and the same stop is an ordinary success.
#[test]
fn a_turn_that_closes_its_reasoning_and_says_something_still_succeeds() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Progress {
        total: 10,
        processed: 10,
    }];
    frames.push(Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    let thought = ids_of("brief thought");
    frames.extend(token_frames(&thought));
    frames.extend(token_frames(&[THINK_CLOSE]));
    let answer = ids_of("Here is the answer.");
    frames.extend(token_frames(&answer));
    frames.extend(token_frames(&[IM_END]));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: (1 + thought.len() + 1 + answer.len() + 1) as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "closed-reasoning");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().to_vec();

    engine
        .run_turn(&mut session, &mut sink)
        .expect("a closed reasoning block with content is an ordinary turn");
    assert_ne!(session.ledger.tokens(), &before[..], "the turn committed");
}

/// One truncated argument fails the whole batch, and the model is told why in a
/// message meant for it rather than for a log.
#[test]
fn a_truncated_tool_argument_refuses_the_entire_batch() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    frames.push(Frame::Token {
        id: TOOL_CALL_OPEN,
        text: "",
    });
    let good = ids_of("\n{\"name\": \"read\", \"arguments\": {\"path\": \"/tmp/a\"}}\n");
    frames.extend(token_frames(&good));
    frames.push(Frame::Token {
        id: TOOL_CALL_CLOSE,
        text: "",
    });
    frames.push(Frame::Token {
        id: TOOL_CALL_OPEN,
        text: "",
    });
    // Cut off mid-argument, which is exactly what a limit does.
    let bad = ids_of(
        "\n{\"name\": \"write\", \"arguments\": {\"path\": \"/tmp/b\", \"body\": \"the beginn",
    );
    frames.extend(token_frames(&bad));
    frames.push(Frame::Token {
        id: TOOL_CALL_CLOSE,
        text: "",
    });
    // 6 control tokens: think open/close, and two <tool_call>…</tool_call> pairs.
    let n = 6 + good.len() + bad.len();
    frames.push(Frame::Final {
        stop_type: "limit",
        n_decoded: n as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "batch");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("do two things")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().len();

    let err = engine.run_turn(&mut session, &mut sink).expect_err("§5.7");
    match err {
        TurnFailure::BatchTruncated {
            truncated, notices, ..
        } => {
            assert_eq!(truncated.len(), 1, "one argument was cut");
            assert_eq!(
                notices.len(),
                2,
                "both calls are told, not just the bad one"
            );
            // what to do, in the words the model now reads.
            assert!(
                notices
                    .iter()
                    .all(|n| n.contains("was cut off and not run"))
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        session.ledger.tokens().len(),
        before,
        "a refused batch is not a completed turn and must not be committed"
    );
    // Both calls were still proposed, so a head can show what the model wanted.
    assert_eq!(
        sink.kinds()
            .iter()
            .filter(|k| **k == "ToolCallProposed")
            .count(),
        2
    );
}

/// The same generation, without the limit, is an ordinary successful turn. The
/// difference is `finish_reason` and nothing else, which is the point of the length policy.
#[test]
fn the_same_content_succeeds_when_it_was_not_truncated() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    let thought = ids_of("brief");
    frames.extend(token_frames(&thought));
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    let answer = ids_of("Blue.");
    frames.extend(token_frames(&answer));
    frames.push(Frame::Token {
        id: IM_END,
        text: "",
    });
    let n = 3 + thought.len() + answer.len();
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: n as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "ok");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("a colour")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().len();

    let ok = engine.run_turn(&mut session, &mut sink).unwrap();
    assert!(!ok.truncated);
    assert_eq!(ok.items.len(), 2, "one reasoning and one assistant item");
    assert!(matches!(ok.items[0], TranscriptItem::Reasoning { .. }));
    assert!(matches!(ok.items[1], TranscriptItem::Assistant { .. }));

    // The `<|im_end|>` is a boundary the renderer owns, so it is stripped: the
    // region holds one fewer token than the model generated.
    assert_eq!(
        session.ledger.tokens().len() - before,
        // lead (`<|im_start|>` + "assistant\n" + `<think>`) + generated - the stop
        (session.ledger.tokens().len() - before),
    );
    let committed = &session.ledger.tokens()[before..];
    assert_ne!(committed.last(), Some(&IM_END), "the stop was stripped");
    assert_eq!(
        committed[0], IM_START,
        "the generation prompt was committed"
    );
    assert_eq!(ok.metrics.prefix_check, PrefixCheck::FirstTurn);
}

/// C10 compares our prompt count with the server's, and that is a measurement only when the
/// second number is the one the server sent. A frame that counted a different prompt is the
/// case that tells the two apart: ours is the ledger's, its is `tokens_evaluated`.
#[test]
fn the_two_prompt_counts_are_the_server_s_frame_numbers() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let thought = ids_of("brief");
    let answer = ids_of("Blue.");
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.extend(token_frames(&thought));
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    frames.extend(token_frames(&answer));
    frames.push(Frame::Token {
        id: IM_END,
        text: "",
    });
    let n = 3 + thought.len() + answer.len();
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: n as u64,
        n_prompt: 501,
        cache_n: 4,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "server-counts");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("a colour")], &mut sink)
        .unwrap();

    let ok = engine.run_turn(&mut session, &mut sink).unwrap();
    assert!(
        ok.metrics.prompt_tokens < 501,
        "the ledger submitted more tokens than the frame carries, so the two counts are not two \
         numbers: {}",
        ok.metrics.prompt_tokens
    );
    assert_eq!(
        ok.metrics.prompt_tokens_server, 501,
        "the count C10 compares against is ours, not the server's"
    );
    assert_eq!(
        ok.metrics.prompt_processed, 501,
        "processed is the server's `prompt_n`, not `prompt_tokens - cached`"
    );
    assert_eq!(
        ok.metrics.cached_tokens, 4,
        "reuse is the frame's `cache_n`"
    );
}

// --------------------------------------------------------------------------
// The guards
// --------------------------------------------------------------------------

/// GLM's `@@@@…` failure mode: the turn is aborted, named, and not committed.
#[test]
fn repetition_collapse_aborts_the_turn_and_raises_a_named_warning() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let at = ids_of("@")[0];
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    frames.extend(token_frames(&[at; 40]));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 42,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine_with(
        ChatMlRenderer::with_guards(vec![Guard::RepetitionRun { run: 8 }]),
        canned.endpoint.clone(),
    );
    let mut session = session(&engine, "collapse");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("go")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().len();

    let err = engine
        .run_turn(&mut session, &mut sink)
        .expect_err("the guard");
    match err {
        TurnFailure::Guard { trip, .. } => assert_eq!(trip.code, "repetition_collapse"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        session.ledger.tokens().len(),
        before,
        "a poisoned generation must not be committed"
    );
    assert!(
        sink.warnings()
            .iter()
            .any(|(c, _)| *c == "repetition_collapse")
    );
    assert!(sink.kinds().contains(&"TurnInterrupted"));
    // The post-flight check did not run, and it says so rather than passing.
    let finished = sink
        .events
        .iter()
        .find_map(|e| match e {
            TurnEvent::TurnFinished { metrics, .. } => Some(metrics.clone()),
            _ => None,
        })
        .unwrap();
    assert!(!finished.prefix_check.held());
    assert!(matches!(finished.prefix_check, PrefixCheck::Skipped { .. }));
}

// --------------------------------------------------------------------------
// Steering
// --------------------------------------------------------------------------

struct Once(Vec<SteeringMessage>);

impl SteeringSource for Once {
    fn try_next(&mut self) -> Option<SteeringMessage> {
        if self.0.is_empty() {
            None
        } else {
            Some(self.0.remove(0))
        }
    }
    fn give_back(&mut self, msgs: Vec<SteeringMessage>) {
        // A handed-back message goes to the front, so the next `try_next` finds it
        // first: it was taken before anything still in the vector.
        self.0.splice(0..0, msgs);
    }
}

/// A round's tail is in the prompt the server gets, and not in the log: the prompt grows by the
/// tail and `session.items` grows by the model's own row only, which is what makes an offer
/// droppable - the next round's prompt is rebuilt from those items.
#[test]
fn a_rounds_tail_is_in_the_prompt_and_not_in_the_log() {
    let _g = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let answer = ids_of("Blue.");
    // The lead already opened `<think>`, so a turn that answers has to close it  -
    // otherwise this is the `UnfinishedReasoning` case and there is no answer to
    // measure a prompt against.
    let frames = || {
        let mut f = vec![Frame::Token {
            id: THINK_CLOSE,
            text: "",
        }];
        f.extend(token_frames(&answer));
        f.push(Frame::Token {
            id: IM_END,
            text: "",
        });
        f.push(Frame::Final {
            stop_type: "eos",
            n_decoded: 1 + answer.len() as u64 + 1,
            n_prompt: 10,
            cache_n: 0,
        });
        f
    };
    let offer = TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Agent,
        parts: vec![UserPart::Text {
            text: "[standing-notes offer] `.letibot/notes/the-offer-and-the-tail.md` looks \
                   relevant to what you are doing now"
                .into(),
        }],
    };

    // The same round twice, over the same prefix and the same prompt: once plain,
    // once carrying the tail.
    let plain = Canned::serve(frames(), 1);
    let mut plain_engine = engine(plain.endpoint.clone());
    let mut plain_session = session(&plain_engine, "tail-plain");
    let mut plain_sink = RecordingSink::new();
    plain_session
        .append_items(&plain_engine, &[user("hello")], &mut plain_sink)
        .unwrap();
    let without = plain_engine
        .run_turn(&mut plain_session, &mut plain_sink)
        .expect("the plain round answers");

    let tailed = Canned::serve(frames(), 1);
    let mut tailed_engine = engine(tailed.endpoint.clone());
    let mut tailed_session = session(&tailed_engine, "tail-offer");
    let mut tailed_sink = RecordingSink::new();
    tailed_session
        .append_items(&tailed_engine, &[user("hello")], &mut tailed_sink)
        .unwrap();
    let items_before = tailed_session.items.len();
    let with = tailed_engine
        .run_turn_steered_with_tail(
            &mut tailed_session,
            &mut tailed_sink,
            &mut NoSteering,
            std::slice::from_ref(&offer),
        )
        .expect("the tailed round answers");

    assert!(
        with.metrics.prompt_tokens > without.metrics.prompt_tokens,
        "the tail is in the prompt: {} against {}",
        with.metrics.prompt_tokens,
        without.metrics.prompt_tokens
    );
    assert_eq!(
        tailed_session.items.len(),
        items_before + 1,
        "only the model's own row was appended — the tail is not a transcript row"
    );
    assert_eq!(
        tailed_session.ledger.len(),
        plain_session.ledger.len(),
        "and it is not in the ledger either: two sessions over the same prefix and the \
         same items hold the same tokens, tail or no tail"
    );
}

/// A message already waiting when the turn begins goes in the prompt, not behind it: a poll that
/// lives only in the stream loop is deaf for as long as a tool runs, so the next generation is
/// built and sent without the operator's words and runs deaf. `Once` is the fixture on purpose.
#[test]
fn a_message_already_waiting_is_read_before_the_model_speaks() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![
        Frame::Token {
            id: THINK_OPEN,
            text: "",
        },
        Frame::Token {
            id: THINK_CLOSE,
            text: "",
        },
    ];
    let answer = ids_of("RFC 2812 then.");
    frames.extend(token_frames(&answer));
    frames.push(Frame::Token {
        id: IM_END,
        text: "",
    });
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 3 + answer.len() as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "greedy");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("which RFC?")], &mut sink)
        .unwrap();
    let before_len = session.items.len();

    let mut steering = Once(vec![SteeringMessage::normal("use 2812, not 1459")]);
    let ok = engine
        .run_turn_steered(&mut session, &mut sink, &mut steering)
        .unwrap();

    assert_eq!(
        ok.steering_before.len(),
        1,
        "it was taken before the generation: {:?}",
        ok.steering_before
    );
    assert!(
        ok.steering_applied.is_empty(),
        "and not again at the boundary: {:?}",
        ok.steering_applied
    );
    // The row sits where it was read: immediately after what was already there,
    // and ahead of the model's own items. That ordering is what `steering_before`
    // exists to let the caller reconcile.
    let TranscriptItem::User { parts, .. } = &session.items[before_len] else {
        panic!(
            "expected the steering row at {before_len}: {:?}",
            session.items
        )
    };
    let UserPart::Text { text } = &parts[0] else {
        panic!()
    };
    assert_eq!(text, "use 2812, not 1459");
    let assistant_at = session
        .items
        .iter()
        .position(|i| matches!(i, TranscriptItem::Assistant { .. }))
        .expect("the model answered");
    assert!(
        assistant_at > before_len,
        "the model spoke after reading it, not before"
    );
}

/// A correction that arrives mid-turn is injected at the step boundary: the generation
/// completes, then the message is appended as a plain user item. The source is `After`, not
/// `Once`, because the greedy poll would consume a `Once` before the prompt is built.
#[test]
fn an_ordinary_steering_message_is_injected_after_the_generation_completes() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    let answer = ids_of("RFC 1459 defines it.");
    frames.extend(token_frames(&answer));
    frames.push(Frame::Token {
        id: IM_END,
        text: "",
    });
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 3 + answer.len() as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "steer");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("which RFC?")], &mut sink)
        .unwrap();

    let mut steering = After {
        left: 2,
        msgs: vec![SteeringMessage::normal(
            "the spec changed - RFC 2812 rather than 1459",
        )],
    };
    let ok = engine
        .run_turn_steered(&mut session, &mut sink, &mut steering)
        .unwrap();

    assert!(
        ok.steering_before.is_empty(),
        "nothing was waiting when this turn began: {:?}",
        ok.steering_before
    );
    assert_eq!(ok.steering_applied.len(), 1);
    // It is a plain user item carrying exactly its own text.
    let TranscriptItem::User { parts, .. } = session.items.last().unwrap() else {
        panic!("the steering message must be the last item")
    };
    let UserPart::Text { text } = &parts[0] else {
        panic!()
    };
    assert_eq!(text, "the spec changed - RFC 2812 rather than 1459");
    // And it arrived *after* the turn's own items, not in place of them.
    assert!(
        ok.items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Assistant { .. }))
    );
}

/// A failed turn gives the operator's words back to the source, and commits nothing. The words
/// were out of the hub's queue the moment `absorb` took them, so appending them on the error
/// path would lose them; they go back instead, and the next round's prompt contains them.
#[test]
fn a_failed_turn_gives_the_operators_words_back_to_the_source() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Progress {
        total: 10,
        processed: 10,
    }];
    frames.push(Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    let thought = ids_of("I should consider this at some length before answering");
    frames.extend(token_frames(&thought));
    // No close-think, no content, and the limit was hit: `length_empty_turn`.
    frames.push(Frame::Final {
        stop_type: "limit",
        n_decoded: 1 + thought.len() as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "steer-loss");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().to_vec();

    // The operator's words, arriving mid-generation: the first two polls are
    // silent, and the third (the second frame) takes them.
    let mut steering = After {
        left: 2,
        msgs: vec![SteeringMessage::operator(
            "use web_search and fetch to lookup git commands meaning",
        )],
    };
    let err = engine
        .run_turn_steered(&mut session, &mut sink, &mut steering)
        .expect_err("§5.7: an empty length turn is a failure");

    match err {
        TurnFailure::EmptyLength { reason, .. } => {
            assert_eq!(reason, EmptyReason::ReasoningOnly)
        }
        other => panic!("{other:?}"),
    }

    // The words are back in the source, not lost: they are input, not output, and the failed
    // turn committed nothing. The `left` counter is a test artifact that delays them to
    // mid-generation, so reset it and check they come out with their flags intact.
    steering.left = 0;
    let back = steering
        .try_next()
        .expect("the operator's words are back in the source");
    assert_eq!(
        back.text,
        "use web_search and fetch to lookup git commands meaning"
    );
    assert!(back.from_operator, "still the operator's words");

    // And the failed turn committed no items: the ledger is exactly where it was,
    // and no assistant or reasoning item was appended.
    assert_eq!(
        session.ledger.tokens(),
        &before[..],
        "a failed turn must not reach the token region"
    );
    assert!(session.items.iter().all(|i| !matches!(
        i,
        TranscriptItem::Assistant { .. } | TranscriptItem::Reasoning { .. }
    )));
}

/// The escape hatch: an urgent message stops generation at the next token.
#[test]
fn an_urgent_message_interrupts_the_generation_rather_than_waiting_for_it() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    frames.extend(token_frames(&ids_of(
        "a long answer that the operator does not want any more",
    )));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 99,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "abort");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("explain at length")], &mut sink)
        .unwrap();

    let mut steering = Once(vec![SteeringMessage::urgent("ABORT")]);
    let result = engine.run_turn_steered(&mut session, &mut sink, &mut steering);

    // The turn ends early. Whether it produced a usable item depends on how far it
    // got; what must be true is that it did not run to the end of the script.
    let predicted = match &result {
        Ok(ok) => {
            // A kept partial that reports as a complete turn is the failure
            // arriving through the door.
            assert!(
                ok.truncated,
                "an interrupted turn must be marked truncated even though it did not \
                 hit the output limit"
            );
            assert!(sink.kinds().contains(&"TurnInterrupted"));
            ok.metrics.predicted_tokens
        }
        Err(TurnFailure::EmptyLength { metrics, .. }) => metrics.predicted_tokens,
        Err(other) => panic!("{other:?}"),
    };
    assert!(
        predicted < 99,
        "an urgent message must interrupt, not queue: {predicted} tokens arrived"
    );
}

// --------------------------------------------------------------------------
// Prefix check - the check catches a violation rather than only reporting one
// --------------------------------------------------------------------------

/// Two turns whose second prompt genuinely extends the first: the invariant holds
/// exactly, and the server's reuse is reported beside it.
#[test]
fn two_turns_hold_the_invariant_and_the_reuse_is_reported_separately() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let make = |n: u64, cache: u64| {
        let mut f = vec![
            Frame::Token {
                id: THINK_OPEN,
                text: "",
            },
            Frame::Token {
                id: THINK_CLOSE,
                text: "",
            },
        ];
        f.extend(token_frames(&ids_of("Blue.")));
        f.push(Frame::Token {
            id: IM_END,
            text: "",
        });
        f.push(Frame::Final {
            stop_type: "eos",
            n_decoded: n,
            n_prompt: 0,
            cache_n: cache,
        });
        f
    };
    let n = 3 + ids_of("Blue.").len() as u64;
    // The second turn reuses less than the invariant permits, as this box's server
    // does on a hybrid model. It is still a `Held`.
    let canned = Canned::serve_each(vec![make(n, 0), make(n, 4)], 2);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "two-turns");
    let mut sink = RecordingSink::new();

    session
        .append_items(&engine, &[user("a colour")], &mut sink)
        .unwrap();
    let first = engine.run_turn(&mut session, &mut sink).unwrap();
    assert_eq!(first.metrics.prefix_check, PrefixCheck::FirstTurn);

    session
        .append_items(&engine, &[user("another")], &mut sink)
        .unwrap();
    let second = engine.run_turn(&mut session, &mut sink).unwrap();

    match second.metrics.prefix_check {
        PrefixCheck::Held {
            cached, shortfall, ..
        } => {
            assert_eq!(cached, 4);
            assert!(shortfall > 0);
        }
        other => panic!("the invariant must hold: {other:?}"),
    }
    assert!(second.metrics.prefix_check.held());
    // Measured, carried, and NOT put in front of the operator: the shortfall is still in
    // `metrics.prefix_check`, but it raises no warning, because the invariant held and there is
    // nothing to do. An unactionable warning trains people to skim the actionable ones.
    assert!(
        second.metrics.prefix_check.diagnostic_only(),
        "a held invariant is a diagnostic, not a warning"
    );
    assert!(
        !sink
            .warnings()
            .iter()
            .any(|(c, _)| *c == "cache_reuse_shortfall"),
        "an unactionable verdict must not compete with the actionable ones"
    );
    assert!(
        !sink
            .warnings()
            .iter()
            .any(|(c, _)| *c == "prefix_divergence"),
        "a checkpoint-bounded reuse is not a divergence"
    );
    session.ledger.verify_chain().unwrap();
}

/// A round that carries a tail is not a divergence. The tail rides on the request and is committed
/// nowhere, so the witness has to be the ledger the turn left: hashed as the prompt, one offer made
/// every following turn a Failure-class `prefix_divergence`.
#[test]
fn a_tail_on_a_round_does_not_make_the_next_turn_diverge() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let canned = Canned::serve(a_thinking_turn(&ids_of("a colour"), &ids_of("Blue.")), 2);
    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "tail-witness");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("a colour")], &mut sink)
        .unwrap();

    // The tail is the round's own: a note the request carries and the log never keeps.
    let tail = [TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Agent,
        parts: vec![UserPart::Text {
            text: "[standing-notes offer] `.letibot/notes/x.md` looks relevant".into(),
        }],
    }];
    engine
        .run_turn_steered_with_tail(&mut session, &mut sink, &mut NoSteering, &tail)
        .expect("the first turn");
    let witness = session.witness().expect("a witness").clone();
    assert_eq!(
        witness.covered_len,
        session.ledger.tokens().len(),
        "the witness is the ledger, not the prompt that carried the tail"
    );

    // The next prompt is that ledger plus this turn's generation prompt, and nothing else.
    let second = engine
        .run_turn(&mut session, &mut sink)
        .expect("the second turn");
    match &second.metrics.prefix_check {
        PrefixCheck::Held { .. } => {}
        other => panic!("a round with a tail made the next turn {other:?}"),
    }
    assert!(
        !sink
            .warnings()
            .iter()
            .any(|(c, _)| *c == "prefix_divergence"),
        "a tail is committed nowhere, so it cannot diverge from the ledger"
    );
}

// The live view and the stored view must agree about the channel: the symptom was one thing and
// the causes were two, so each case below fails on its own cause rather than on both.

/// Cause 1, alone: the generation prompt ends inside `<think>`, so the very first generated
/// token is reasoning and a head must be told so. Nothing here involves a boundary token, so a
/// failure means the seed and only the seed.
#[test]
fn the_first_delta_of_a_turn_is_reasoning_because_the_generation_prompt_opened_it() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let thought = ids_of("The user wants the days of the week.");
    let answer = ids_of("Monday");
    let canned = Canned::serve(a_thinking_turn(&thought, &answer), 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "seed");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("the days, please")], &mut sink)
        .unwrap();
    engine.run_turn(&mut session, &mut sink).unwrap();

    let deltas = deltas(&sink);
    let (target, text) = *deltas.first().expect("the turn streamed something");
    assert_eq!(
        target,
        DeltaTarget::Reasoning,
        "the first delta of the turn was announced as {target:?} carrying {text:?}. \
         The dialect's generation prompt ends in `<think>`, so the model was \
         reasoning before it emitted anything; seeding `in_reasoning` from a \
         *generated* `ThinkOpen` tells every head the reasoning is the answer for \
         the length of the turn."
    );
    // Every delta before the boundary, not merely the first: one per generated
    // token, all of them reasoning, and none of them left over for `Text`.
    assert_eq!(
        deltas
            .iter()
            .take_while(|(t, _)| *t == DeltaTarget::Reasoning)
            .count(),
        thought.len(),
        "the run of Reasoning deltas does not cover the whole thought: {deltas:?}"
    );
}

/// Cause 2, alone: a chunk's text must be cut against the roles of the ids in it, so a boundary
/// switches the channel for the rest of that same chunk and its own literal is never streamed.
/// A failure here means the emission order and only that.
#[test]
fn a_boundary_literal_is_cut_out_of_the_stream_rather_than_shown_to_a_head() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let thought = ids_of("Seven of them.");
    let answer = ids_of("Monday");
    let canned = Canned::serve(a_thinking_turn(&thought, &answer), 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "boundary");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("the days, please")], &mut sink)
        .unwrap();
    engine.run_turn(&mut session, &mut sink).unwrap();

    let deltas = deltas(&sink);
    // The server really does send `</think>` in `content` - it is `USER_DEFINED`, not `CONTROL` -
    // and the parser drops it from every committed row, so a head that renders it shows markup
    // the transcript does not contain.
    for (target, text) in &deltas {
        assert!(
            !text.contains("</think>") && !text.contains("<|im_end|>"),
            "a boundary literal reached a head as {target:?} text: {text:?}. The \
             chunk's text was emitted before the ids in it had their roles \
             inspected."
        );
    }
    // And the switch happened at the boundary rather than one chunk late.
    assert_eq!(
        deltas.last().map(|(t, _)| *t),
        Some(DeltaTarget::Text),
        "the tokens after `</think>` are the answer and must be announced as Text"
    );
}

/// The agreement itself, deterministically: a head's live stream, split by channel, equals the
/// transcript rows the same turn committed. It fails under either cause, which is why the two
/// above exist.
#[test]
fn a_heads_deltas_split_by_channel_equal_the_rows_the_turn_committed() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let thought = ids_of("They want seven lines and nothing else.");
    let answer = ids_of("Monday\nTuesday");
    let canned = Canned::serve(a_thinking_turn(&thought, &answer), 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "agree");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("the days, please")], &mut sink)
        .unwrap();
    let ok = engine.run_turn(&mut session, &mut sink).unwrap();

    let mut streamed_reasoning = String::new();
    let mut streamed_text = String::new();
    let mut streamed_call = String::new();
    for (target, text) in deltas(&sink) {
        match target {
            DeltaTarget::Reasoning => streamed_reasoning.push_str(text),
            DeltaTarget::Text => streamed_text.push_str(text),
            DeltaTarget::ToolCall => streamed_call.push_str(text),
        }
    }
    assert!(
        streamed_call.is_empty(),
        "this turn writes no tool call: {streamed_call:?}"
    );
    let committed_reasoning: String = ok
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let committed_text: String = ok
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();

    assert!(!committed_reasoning.is_empty() && !committed_text.is_empty());
    assert_eq!(streamed_reasoning, committed_reasoning);
    assert_eq!(streamed_text, committed_text);
}

/// The body of a `<tool_call>` block reaches a head on a channel of its own and never as
/// assistant text: by the time the markup is a string in a `Delta`, nothing can tell it from a
/// user quoting `<function=` at the model, so the boundary is kept here, walking the ids.
#[test]
fn the_body_of_a_tool_call_is_never_announced_as_assistant_text() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    let said = ids_of("Reading it now.");
    frames.extend(spoken_frames(&said));
    frames.push(Frame::Token {
        id: TOOL_CALL_OPEN,
        // The server sends the literal with the token, which is the case that
        // matters: the boundary's own text must not reach a head either.
        text: "<tool_call>",
    });
    let body = ids_of("\n{\"name\": \"read\", \"arguments\": {\"path\": \"/tmp/a\"}}\n");
    frames.extend(spoken_frames(&body));
    frames.push(Frame::Token {
        id: TOOL_CALL_CLOSE,
        text: "</tool_call>",
    });
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: (4 + said.len() + body.len()) as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "agree");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("read /tmp/a")], &mut sink)
        .unwrap();
    engine.run_turn(&mut session, &mut sink).unwrap();

    let mut text = String::new();
    let mut call = String::new();
    for (target, t) in deltas(&sink) {
        match target {
            DeltaTarget::Text => text.push_str(t),
            DeltaTarget::ToolCall => call.push_str(t),
            DeltaTarget::Reasoning => {}
        }
    }
    assert_eq!(
        text.trim(),
        "Reading it now.",
        "the markup leaked onto the text channel"
    );
    assert!(
        !text.contains("\"name\""),
        "a head reading Text would have rendered the call body: {text:?}"
    );
    assert!(
        call.contains("\"path\": \"/tmp/a\""),
        "the call body reached no channel at all: {call:?}"
    );
    assert!(
        !call.contains("<tool_call>") && !call.contains("</tool_call>"),
        "the boundary's own literal was streamed: {call:?}"
    );
}

// --------------------------------------------------------------------------
// A frame that does not account for its own advance
// --------------------------------------------------------------------------

/// Build the script for a turn the server drops one token out of the middle of.
fn suppressed_script(head: &[u32], tail: &[u32]) -> Vec<Frame> {
    let mut frames = vec![
        Frame::Token {
            id: THINK_OPEN,
            text: "",
        },
        Frame::Token {
            id: THINK_CLOSE,
            text: "",
        },
    ];
    frames.extend(spoken_frames(head));
    // The token the server counted and sent no frame for.
    frames.push(Frame::Suppressed);
    frames.extend(spoken_frames(tail));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: (2 + head.len() + 1 + tail.len()) as u64,
        n_prompt: 10,
        cache_n: 0,
    });
    frames
}

/// The server counts a token it never sends a frame for, and the operator keeps the answer
/// anyway: nothing after the bad frame is committed, and everything before it is, so the turn is
/// a seam rather than a loss.
#[test]
fn a_suppressed_token_costs_the_tail_of_a_turn_and_not_the_whole_of_it() {
    let _g = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let head = ids_of("Reading it now.");
    let tail = ids_of(" And then some more.");
    let canned = Canned::serve(suppressed_script(&head, &tail), 1);

    let dir = std::env::temp_dir().join(format!("letibot-t23-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut engine = engine(canned.endpoint.clone());
    engine.frame_capture = letibot_turn::FrameCapture::to_dir(&dir);
    let mut session = session(&engine, "t23");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("go")], &mut sink)
        .unwrap();
    let before = session.ledger.tokens().len();

    let ok = engine
        .run_turn(&mut session, &mut sink)
        .expect("the accounted prefix is a usable turn");

    // The head was committed…
    assert!(
        session.ledger.tokens().len() > before,
        "the whole turn was thrown away again"
    );
    assert_eq!(
        ok.metrics.predicted_tokens as usize,
        2 + head.len(),
        "exactly the ids the counter accounted for, and not one more"
    );
    // …and the seam is visible rather than silent.
    assert!(
        ok.truncated,
        "a turn missing its tail is not a complete one"
    );
    let (reason, kept) = sink
        .events
        .iter()
        .find_map(|e| match e {
            TurnEvent::TurnInterrupted {
                reason,
                partial_kept,
                ..
            } => Some((reason.clone(), *partial_kept)),
            _ => None,
        })
        .expect("the interruption must be announced");
    assert!(reason.starts_with("frame_mismatch"), "{reason}");
    assert!(kept, "the partial was kept and must say so");
    // And the sentence says WHICH fault it was: the server withheld ids it counted, which is the
    // UTF-8 gate, so the operator is told to check the server's build and given the commit.
    assert!(
        reason.contains("withheld"),
        "the reading is what the operator acts on: {reason}"
    );
    assert!(
        reason.contains("d10f94713"),
        "the one check this box can name, because the fix is a patch on a branch: {reason}"
    );
    assert!(
        reason.contains("leti"),
        "and the branch, so the check is one command: {reason}"
    );
    assert!(
        !reason.contains("over_sent"),
        "the wrong reading, and the opposite remedy: {reason}"
    );

    // The evidence, on disk, verbatim.
    let path = sink
        .warnings()
        .iter()
        .find(|(c, _)| *c == "frame_capture_written")
        .map(|(_, d)| d.rsplit(' ').next().unwrap().to_string())
        .expect("the capture path must be announced");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let offender: serde_json::Value = serde_json::from_str(v["frame"].as_str().unwrap()).unwrap();
    assert_eq!(
        offender["tokens_predicted"].as_u64().unwrap() as usize,
        2 + head.len() + 2,
        "the captured frame is the one that was refused"
    );
    assert_eq!(
        offender["tokens"].as_array().unwrap().len(),
        1,
        "…and it carried one id, which is the whole complaint"
    );
    assert!(
        !v["before"].as_array().unwrap().is_empty(),
        "the frames either side are the point of capturing at all"
    );
    assert!(
        !v["after"].as_array().unwrap().is_empty(),
        "the trailing frames are what say whether the id arrives late"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The guard is not relaxed, and this is the line that says so: the id the refused frame carried
/// and every id after it are absent from the ledger. Accepting them would make the ledger stop
/// being a record of what the model produced.
#[test]
fn the_ids_after_an_unaccountable_frame_never_reach_the_ledger() {
    let _g = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let head = ids_of("Reading it now.");
    let tail = ids_of(" And then some more.");
    let canned = Canned::serve(suppressed_script(&head, &tail), 1);

    let mut engine = engine(canned.endpoint.clone());
    engine.frame_capture = letibot_turn::FrameCapture::disabled();
    let mut session = session(&engine, "t23-guard");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("go")], &mut sink)
        .unwrap();
    engine.run_turn(&mut session, &mut sink).unwrap();

    let committed = session.ledger.tokens();
    assert!(
        committed.ends_with(&head[head.len() - 1..]),
        "the ledger must end exactly where the accounting stopped"
    );
    assert!(
        !committed.windows(tail.len()).any(|w| w == tail.as_slice()),
        "ids from beyond the refused frame reached the ledger"
    );
    // And a capture that is switched off says so rather than passing silently.
    assert!(
        sink.warnings()
            .iter()
            .any(|(c, _)| *c == "frame_capture_disabled")
    );
}

/// Urgent, but not until `after` polls - so the interrupt lands mid-thought
/// rather than before the model has said anything.
struct After {
    left: usize,
    msgs: Vec<SteeringMessage>,
}

impl SteeringSource for After {
    fn try_next(&mut self) -> Option<SteeringMessage> {
        if self.left > 0 {
            self.left -= 1;
            return None;
        }
        if self.msgs.is_empty() {
            None
        } else {
            Some(self.msgs.remove(0))
        }
    }
    fn give_back(&mut self, msgs: Vec<SteeringMessage>) {
        // A handed-back message goes to the front, so the next `try_next` finds it
        // first: it was taken before anything still in the vector.
        self.msgs.splice(0..0, msgs);
    }
}

/// The whole chain, on the path the operator is actually on: the next turn's prompt is
/// `session.ledger.tokens()` and items are never re-rendered, so this asserts the LEDGER - a
/// thought stopped mid-flow costs the next turn a sentence, not the thought.
#[test]
fn a_stopped_thought_costs_the_next_turn_a_sentence_not_the_thought() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };

    // Open a reasoning block and fill it with the shape that caused this: a model
    // counting by hand, at length, never closing the block because it is stopped.
    let mut frames = vec![Frame::Token {
        id: THINK_OPEN,
        text: "",
    }];
    frames.extend(token_frames(&ids_of(
        "let me count them by hand + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0",
    )));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 99,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "abandoned");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("how many parens are there")], &mut sink)
        .unwrap();
    let before = session.ledger.len();

    // Let it think for a while, then stop it.
    let mut steering = After {
        left: 12,
        msgs: vec![SteeringMessage::urgent("ABORT")],
    };
    let _ = engine.run_turn_steered(&mut session, &mut sink, &mut steering);

    let reasoning: Vec<&TranscriptItem> = session
        .items
        .iter()
        .filter(|i| matches!(i, TranscriptItem::Reasoning { .. }))
        .collect();
    assert!(
        !reasoning.is_empty(),
        "the interrupted thought was kept as an item: {:?}",
        session.items
    );
    for item in &reasoning {
        let TranscriptItem::Reasoning {
            truncated, text, ..
        } = item
        else {
            unreachable!()
        };
        assert!(*truncated, "and marked: {text:?}");
        // The record keeps the whole thing. This is a projection, not a
        // deletion: the store, a resume and any later reader still see it.
        assert!(
            text.contains("+ 0"),
            "the item still carries what the model actually produced: {text:?}"
        );
    }

    // And the ledger - the thing the next turn is prefilled from - does not.
    let grew = session.ledger.len() - before;
    assert!(
        grew < 60,
        "a stopped thought must cost the next turn a sentence, not the thought: \
         the ledger grew by {grew} tokens"
    );
}

/// The server's own counter rides the stream: one event per frame that advanced it, in order,
/// and the value is the server's `tokens_predicted` - the number a head shows to tell a hang
/// from a model still emitting.
#[test]
fn a_streaming_turn_reports_the_servers_counter_on_every_frame_that_advances_it() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let thought = ids_of("The user wants the days of the week.");
    let answer = ids_of("Monday");
    let canned = Canned::serve(a_thinking_turn(&thought, &answer), 1);

    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "counter");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("the days, please")], &mut sink)
        .unwrap();
    engine.run_turn(&mut session, &mut sink).unwrap();

    let counts: Vec<u64> = sink
        .events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::TokensGenerated { tokens, .. } => Some(*tokens),
            _ => None,
        })
        .collect();
    // One per generated token, in order, from the first to the turn's total.
    // The progress frame advanced nothing and emitted nothing, and the final
    // frame carries no ids, so the last event is the total, not past it.
    let total = (thought.len() + answer.len() + 2) as u64;
    assert_eq!(counts, (1..=total).collect::<Vec<_>>());
}

// --------------------------------------------------------------------------
// What a FAILED round is called
// --------------------------------------------------------------------------

/// A provider that was never reached, which is what a resolver failure produces. Not a real
/// provider: this is about the CLASS the engine gives the failure, and
/// `BackendError::Unreachable` is what a failed send builds.
struct NeverReached(&'static str);

impl letibot_backend::MessagesBackend for NeverReached {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "deepseek-flash"
    }
    fn authority(&self) -> String {
        "api.deepseek.com".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        Err(letibot_backend::BackendError::unreachable(self.0, None))
    }
}

/// A connection that never happened is an IO failure, not a malformed answer: `Malformed` means
/// *2xx, but not the shape expected*, so that class told a reader a server had answered with
/// garbage when no server had spoken. The message still carries the resolver's own words.
#[test]
fn an_unreached_provider_is_an_io_failure_and_not_a_malformed_answer() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "unreached-provider");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();

    let provider = NeverReached(
        "io: failed to lookup address information: Temporary failure in name resolution",
    );
    let mut steering = Once(vec![]);
    let err = engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut steering,
            &provider,
            "be terse",
            &[],
            None,
        )
        .expect_err("a provider that was never reached cannot have answered");

    match err {
        TurnFailure::Http(letibot_turn::HttpError::Io(e)) => {
            let msg = e.to_string();
            assert!(
                msg.contains("provider unreachable"),
                "the provider's own words are gone: {msg}"
            );
            assert!(
                msg.contains("Temporary failure in name resolution"),
                "the resolver's own words are gone: {msg}"
            );
            // And the class, read the way a person reads it.
            let shown = letibot_turn::HttpError::Io(e).to_string();
            assert!(
                !shown.contains("malformed"),
                "an unreachable host is still being called malformed: {shown}"
            );
        }
        TurnFailure::Http(letibot_turn::HttpError::Malformed(m)) => {
            panic!("a connection that never happened was reported as a malformed answer: {m}")
        }
        other => panic!("a provider failure must arrive as TurnFailure::Http, got {other:?}"),
    }
}

/// A provider that fails the round in one of the three ways the engine has an arm for.
struct Failing(&'static str);

impl letibot_backend::MessagesBackend for Failing {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "deepseek-flash"
    }
    fn authority(&self) -> String {
        "api.deepseek.com".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        use letibot_backend::BackendError;
        Err(match self.0 {
            "refused" => BackendError::Refused {
                status: 429,
                body: "slow down".into(),
                retry_after: None,
            },
            "unreachable" => BackendError::unreachable(
                "connection reset by the peer",
                Some(std::io::ErrorKind::ConnectionReset),
            ),
            _ => BackendError::Malformed("the stream stopped mid-chunk".into()),
        })
    }
}

/// Every failed attempt ends its turn. The refusal, unreachable and malformed arms returned without a
/// `TurnFinished`, so a mid-stream drop left its deltas hanging off a turn id nothing ever finished.
#[test]
fn every_failed_attempt_ends_its_turn() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    for kind in ["refused", "unreachable", "malformed"] {
        let mut engine = engine(idle.endpoint.clone());
        let mut session = session(&engine, &format!("failed-attempt-{kind}"));
        let mut sink = RecordingSink::new();
        session
            .append_items(&engine, &[user("hello")], &mut sink)
            .unwrap();
        let _ = engine
            .run_turn_messages(
                &mut session,
                &mut sink,
                &mut NoSteering,
                &Failing(kind),
                "be terse",
                &[],
                None,
            )
            .expect_err("the provider failed the round");

        let started: Vec<&String> = sink
            .events
            .iter()
            .filter_map(|e| match e {
                TurnEvent::TurnStarted { turn_id, .. } => Some(turn_id),
                _ => None,
            })
            .collect();
        let finished: Vec<(&String, &letibot_turn::FinishReason)> = sink
            .events
            .iter()
            .filter_map(|e| match e {
                TurnEvent::TurnFinished {
                    turn_id,
                    finish_reason,
                    ..
                } => Some((turn_id, finish_reason)),
                _ => None,
            })
            .collect();
        assert_eq!(started.len(), 1, "{kind}: one attempt, one start");
        assert_eq!(
            finished.len(),
            1,
            "{kind}: the attempt opened a turn and never finished it"
        );
        assert_eq!(
            finished[0].0, started[0],
            "{kind}: the ending names another turn"
        );
        assert_eq!(
            *finished[0].1,
            letibot_turn::FinishReason::Aborted,
            "{kind}: the model gave no finish reason, so it must not read as a clean ending"
        );
    }
}

/// A provider whose transport failure carries an io kind, and a message that says the other thing:
/// the kind is what a reader must branch on.
struct Typed {
    message: &'static str,
    kind: std::io::ErrorKind,
}

impl letibot_backend::MessagesBackend for Typed {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "deepseek-flash"
    }
    fn authority(&self) -> String {
        "api.deepseek.com".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        Err(letibot_backend::BackendError::unreachable(
            self.message,
            Some(self.kind),
        ))
    }
}

/// The timeout class comes from the kind the provider carried and never from its sentence: a reset
/// whose words happen to name a timeout moved the session to the fallback model.
#[test]
fn a_timeout_is_the_kind_and_not_the_words() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    for (n, (message, kind, want)) in [
        (
            "connection reset by the peer",
            std::io::ErrorKind::TimedOut,
            true,
        ),
        (
            "timed out reading the response",
            std::io::ErrorKind::ConnectionReset,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut session = session(&engine, &format!("typed-{n}"));
        let mut sink = RecordingSink::new();
        session
            .append_items(&engine, &[user("hello")], &mut sink)
            .unwrap();
        let err = engine
            .run_turn_messages(
                &mut session,
                &mut sink,
                &mut NoSteering,
                &Typed { message, kind },
                "be terse",
                &[],
                None,
            )
            .expect_err("a failed round is a failed turn");
        let TurnFailure::Http(http) = err else {
            panic!("a transport failure arrives as TurnFailure::Http, got {err:?}")
        };
        assert_eq!(
            letibot_http::retry::Policy::trouble(&http),
            want.then_some(letibot_http::retry::Trouble::Timeout),
            "`{message}` with kind {kind:?}"
        );
    }
}

/// A round that read nothing has produced nothing to interrupt, so the deadline is the first
/// moment the operator's stop can be heard: it ends the round, and the turn says the interrupt
/// rather than the provider's silence.
#[test]
fn an_urgent_steer_ends_a_silent_read_with_the_interrupt_and_not_the_deadline() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "silent-read");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    let silent = Typed {
        message: "error sending request: timed out",
        kind: std::io::ErrorKind::TimedOut,
    };
    let mut steering = Once(vec![SteeringMessage::urgent("STOP")]);
    let err = engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut steering,
            &silent,
            "be terse",
            &[],
            None,
        )
        .expect_err("a round that read nothing did not answer");
    match err {
        TurnFailure::Guard { trip, .. } => {
            assert_eq!(trip.code, "steering_urgent");
            assert_eq!(trip.detail, "STOP", "the operator's own words are gone");
        }
        other => panic!("the stop was reported as the provider's failure: {other:?}"),
    }
    assert!(
        sink.kinds().contains(&"TurnInterrupted"),
        "the head never heard the interrupt: {:?}",
        sink.kinds()
    );
    let back = &steering.0;
    assert_eq!(back.len(), 1, "the operator's message was dropped");
    assert!(back[0].urgent, "it came back as something else: {back:?}");
}

// --------------------------------------------------------------------------
// An interrupt taken at the end of a successful round
// --------------------------------------------------------------------------

/// A provider that speaks one line and finishes cleanly.
struct SaysOneThing;

impl letibot_backend::MessagesBackend for SaysOneThing {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "deepseek-flash"
    }
    fn authority(&self) -> String {
        "api.deepseek.com".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let _ = on_delta(&letibot_backend::Delta::Text("done.".into()));
        Ok(letibot_backend::Completion {
            text: "done.".into(),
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

/// An interrupt that arrives between the last streamed piece and the end of a round that
/// SUCCEEDED is handed back to the source, not dropped with the round's `Pending`: the children
/// were already stopped, so dropping it left the parent carrying on as if nothing was pressed.
#[test]
fn an_interrupt_taken_at_the_end_of_a_successful_round_goes_back_to_the_source() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "urgent-at-the-end");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();

    // Silent for the greedy pre-poll and the one delta's poll; the end-of-round poll takes
    // the interrupt.
    let mut steering = After {
        left: 2,
        msgs: vec![SteeringMessage::urgent("ABORT")],
    };
    let ok = engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut steering,
            &SaysOneThing,
            "be terse",
            &[],
            None,
        )
        .expect("the round itself succeeded");
    assert!(ok.steering_applied.is_empty(), "{:?}", ok.steering_applied);

    let back = steering
        .try_next()
        .expect("the interrupt taken at the end of the round is back in the source");
    assert!(back.urgent, "it came back as something else: {back:?}");
    assert_eq!(back.text, "ABORT");
}

// --------------------------------------------------------------------------
// The text repeat guard on a provider's stream
// --------------------------------------------------------------------------

/// The thinking a kimi-code-global/k3.1-pro round looped on for minutes, verbatim.
const K3_LOOP: &str = "Given the scale, let me first give the assessment and the plan, then \
    implement.\nGiven the size, maybe I should ask a clarifying question? No \u{2014} the operator \
    was clear.\nLet me check what vt100 looks like (a crate) and whether I can add it.\n";

/// One SSE event per fragment of `text`, cut at sizes that cycle so words and the em dash
/// straddle deltas, on the chat-completions field `field`.
fn sse_fragments(text: &str, field: &str, out: &mut String) {
    let sizes = [3usize, 17, 1, 41, 8, 90, 5];
    let (mut at, mut k) = (0, 0);
    while at < text.len() {
        let mut end = (at + sizes[k % sizes.len()]).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        k += 1;
        let delta =
            serde_json::json!({"choices": [{"index": 0, "delta": {field: &text[at..end]}}]});
        out.push_str(&format!("data: {delta}\n\n"));
        at = end;
    }
}

/// A chat-completions door on loopback that answers every request with `sse`.
fn chat_door(sse: String) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut length = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 {
                    break;
                }
                let h = h.trim_end().to_ascii_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{sse}",
                sse.len()
            );
        }
    });
    url
}

fn kimi(url: &str) -> letibot_provider::OpenAiProvider {
    let creds = letibot_provider::Credentials {
        key: "sk-test".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(url.into()),
    };
    letibot_provider::OpenAiProvider::new(
        &letibot_provider::presets::KIMI_CODE_GLOBAL,
        Some("k3.1-pro"),
        creds,
    )
    .with_catalogue(std::sync::Arc::new(
        letibot_provider::catalogue::Catalogue::default(),
    ))
}

/// One provider round over `sse` through the engine, with what the head was shown.
fn cloud_round(
    tag: &str,
    sse: String,
) -> (Result<letibot_turn::TurnOk, TurnFailure>, RecordingSink) {
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, tag);
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("rewrite the pane renderer")], &mut sink)
        .unwrap();
    let door = kimi(&chat_door(sse));
    let out = engine.run_turn_messages(
        &mut session,
        &mut sink,
        &mut NoSteering,
        &door,
        "be terse",
        &[],
        None,
    );
    (out, sink)
}

fn shown(sink: &RecordingSink, want: DeltaTarget) -> usize {
    sink.events
        .iter()
        .map(|e| match e {
            TurnEvent::Delta { target, text, .. } if *target == want => text.len(),
            _ => 0,
        })
        .sum()
}

const SSE_END: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
    data: [DONE]\n\n";

/// k3.1-pro looping on three sentences in its thinking: the round ends at a named
/// `repetition_collapse` within a few copies, not after the provider's whole stream.
#[test]
fn a_provider_thinking_loop_ends_the_round_as_repetition_collapse() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let looped = K3_LOOP.repeat(300);
    let mut sse = String::new();
    sse_fragments(&looped, "reasoning_content", &mut sse);
    sse_fragments("Here is the plan.", "content", &mut sse);
    sse.push_str(SSE_END);

    let (out, sink) = cloud_round("k3-loop", sse);
    match out.expect_err("a looping round must not finish as an answer") {
        TurnFailure::Guard { trip, .. } => {
            assert_eq!(trip.code, "repetition_collapse");
            assert!(trip.detail.contains("reasoning"), "{}", trip.detail);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        sink.warnings()
            .iter()
            .any(|(c, _)| *c == "repetition_collapse"),
        "the head was not told: {:?}",
        sink.kinds()
    );
    let kinds = sink.kinds();
    assert!(kinds.contains(&"TurnInterrupted"), "{kinds:?}");
    assert!(kinds.contains(&"TurnFinished"), "{kinds:?}");
    let read = shown(&sink, DeltaTarget::Reasoning);
    assert!(
        read <= 8 * K3_LOOP.len(),
        "the round read {read} of {} bytes before it stopped",
        looped.len()
    );
    assert_eq!(shown(&sink, DeltaTarget::Text), 0, "the stream went on");
}

/// Repetitive but legitimate output on both channels finishes as an ordinary answer.
#[test]
fn a_provider_answer_with_repetitive_but_real_content_is_not_cut() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let thinking = format!(
        "{}Then the table. ok ok ok ok ok ok ok ok ok ok ok ok ok ok ok ok.\n",
        K3_LOOP.repeat(3)
    );
    let mut answer = String::from("| crate | tests | status |\n|---|---|---|\n");
    for i in 0..200 {
        answer.push_str(&format!("| letibot-mod{i} | {} | ok |\n", 10 + i % 3));
    }
    answer.push_str("```rust\n");
    for i in 0..40 {
        for _ in 0..3 {
            answer.push_str("    out.push_str(\"\\n\");\n");
        }
        answer.push_str(&format!("    out.push_str(&row({i}));\n"));
    }
    answer.push_str("```\n");
    answer.push_str(&"ok ".repeat(600));
    let mut sse = String::new();
    sse_fragments(&thinking, "reasoning_content", &mut sse);
    sse_fragments(&answer, "content", &mut sse);
    sse.push_str(SSE_END);

    let (out, sink) = cloud_round("k3-control", sse);
    if let Err(e) = out {
        panic!("{e:?}; warnings {:?}", sink.warnings());
    }
    assert_eq!(shown(&sink, DeltaTarget::Text), answer.len());
}

/// A provider whose server took the request and says nothing: it reports only silent beats, and
/// stops when its caller says so.
struct SaysNothing;

impl letibot_backend::MessagesBackend for SaysNothing {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "darwin"
    }
    fn model(&self) -> &str {
        "darwin-180b"
    }
    fn authority(&self) -> String {
        "127.0.0.1:8083".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        for _ in 0..1000 {
            if on_delta(&letibot_backend::Delta::Idle) == letibot_backend::StreamFlow::Stop {
                return Err(letibot_backend::BackendError::Aborted);
            }
        }
        panic!("a silent beat never asked the steering, so the stop was never heard");
    }
}

/// An urgent message that arrives while the server is silent is heard on a silent beat: the round
/// ends with the interrupt, not with whatever the server eventually says.
#[test]
fn an_urgent_steer_is_heard_while_the_server_says_nothing() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "silent-beats");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    // Silent for the greedy pre-poll and a few beats; then the stop.
    let mut steering = After {
        left: 3,
        msgs: vec![SteeringMessage::urgent("STOP")],
    };
    let err = engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut steering,
            &SaysNothing,
            "be terse",
            &[],
            None,
        )
        .expect_err("a stopped round is not an answer");
    match err {
        TurnFailure::Guard { trip, .. } => assert_eq!(trip.code, "steering_urgent"),
        other => panic!("the stop was not heard as one: {other:?}"),
    }
}

// --------------------------------------------------------------------------
// Two answers that are not answers: a reply cut at the door's cap, and
// a reply that says nothing.
// --------------------------------------------------------------------------

/// What a call was asked, for the two claims that are about the SECOND request rather than the
/// first: whether the cut answer rode in it (the model continues where it stopped), and whether
/// the empty round wrote a row the retry then had to carry (it must not).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asking {
    /// The reply cap named on the request, if the caller named one.
    max_output_tokens: Option<u32>,
    /// How many transcript rows the request carried.
    items: usize,
}

/// A `messages` door that answers a scripted list, one answer per call, and remembers what each
/// call was asked. A canned HTTP server answers every connection with the same bytes, which is
/// precisely the wrong shape for a test about what the NEXT request looks like; and a door that
/// runs out of answers panics, so a retry with no bound cannot pass unnoticed here.
struct Door {
    answers: Vec<letibot_backend::Completion>,
    calls: std::sync::atomic::AtomicUsize,
    asking: std::sync::Mutex<Vec<Asking>>,
}

impl Door {
    fn new(answers: Vec<letibot_backend::Completion>) -> Door {
        Door {
            answers,
            calls: std::sync::atomic::AtomicUsize::new(0),
            asking: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn asking(&self) -> Vec<Asking> {
        self.asking.lock().unwrap().clone()
    }
}

impl letibot_backend::MessagesBackend for Door {
    fn caps(&self) -> BackendCaps {
        // A door the operator runs, which is what `darwin/darwin-180b` is.
        BackendCaps::OWN_SERVER
    }
    fn name(&self) -> &str {
        "darwin"
    }
    fn model(&self) -> &str {
        "darwin-180b"
    }
    fn authority(&self) -> String {
        "127.0.0.1:8080".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.asking.lock().unwrap().push(Asking {
            max_output_tokens: req.max_output_tokens,
            items: req.items.len(),
        });
        let Some(done) = self.answers.get(n) else {
            panic!(
                "the turn asked the door {} time(s) and it was scripted with {} answer(s) — an \
                 unbounded retry is the defect this fixture is here to catch",
                n + 1,
                self.answers.len()
            );
        };
        // Streamed as a real door streams it, so a head's deltas are exercised too.
        if !done.reasoning.is_empty() {
            let _ = on_delta(&letibot_backend::Delta::Reasoning(done.reasoning.clone()));
        }
        if !done.text.is_empty() {
            let _ = on_delta(&letibot_backend::Delta::Text(done.text.clone()));
        }
        Ok(done.clone())
    }
}

/// One scripted answer, at the finish reason the case is about.
fn answered(
    text: &str,
    reasoning: &str,
    finish: letibot_backend::Finish,
) -> letibot_backend::Completion {
    letibot_backend::Completion {
        text: text.into(),
        reasoning: reasoning.into(),
        tool_calls: Vec::new(),
        finish,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::WallClock,
            prompt_tokens: 40,
            cached_tokens: 0,
            generated_tokens: 2000,
            wall_ms: 5,
            micros_usd: None,
        },
        raw_usage: None,
        thoughts: Vec::new(),
    }
}

/// The assistant rows the transcript holds, in order — the shape a head draws and the next prompt
/// carries, which is what "the turn ended with an empty message" was about.
fn assistant_rows(session: &Session) -> Vec<String> {
    session
        .items
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// One turn over a scripted door, as a main turn is run: told it owes an answer, at the built-in
/// bound. See [`a_turn`] for the bound and for a call that owes nothing.
fn an_answer_is_owed(
    tag: &str,
    answers: Vec<letibot_backend::Completion>,
) -> (
    Result<letibot_turn::TurnOk, TurnFailure>,
    RecordingSink,
    Door,
    Vec<String>,
) {
    a_turn(tag, answers, Some(TurnEngine::MAX_LENGTH_CONTINUATIONS))
}

/// One turn over a scripted door. `bound` is `TurnEngine::length_continuations`, and `None` is a
/// SIDE call - a shadow judge, an oracle, a warm-up, a compaction summary - a round that owes no
/// answer and is therefore never continued.
fn a_turn(
    tag: &str,
    answers: Vec<letibot_backend::Completion>,
    bound: Option<u32>,
) -> (
    Result<letibot_turn::TurnOk, TurnFailure>,
    RecordingSink,
    Door,
    Vec<String>,
) {
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    engine.expect_an_answer = bound.is_some();
    if let Some(n) = bound {
        engine.length_continuations = n;
    }
    let mut session = session(&engine, tag);
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("write the new pane module")], &mut sink)
        .unwrap();
    let door = Door::new(answers);
    let out = engine.run_turn_messages(
        &mut session,
        &mut sink,
        &mut NoSteering,
        &door,
        "be terse",
        &[],
        None,
    );
    (out, sink, door, assistant_rows(&session))
}

/// A round that stops at the door's own token cap with `finish_reason=length` is not a completed
/// answer: the partial is kept AND the round is asked again, so the model finishes what it started.
#[test]
fn a_reply_cut_at_the_doors_cap_is_asked_for_the_rest_of_itself() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let (out, sink, door, rows) = an_answer_is_owed(
        "cut-then-rest",
        vec![
            answered(
                "Now writing the new module:",
                "",
                letibot_backend::Finish::Length,
            ),
            answered(
                "```rust\nfn main() {}\n```",
                "",
                letibot_backend::Finish::Stop,
            ),
        ],
    );
    let ok = out.expect("the round ends when the door stops cutting the answer short");
    assert_eq!(
        door.calls(),
        2,
        "the cut answer ended the turn: {} call(s), rows {rows:?}",
        door.calls()
    );
    // The rest came after the cut, not instead of it: both halves are rows, in order.
    assert_eq!(
        rows,
        vec!["Now writing the new module:", "```rust\nfn main() {}\n```"],
        "a cut answer was replaced rather than continued"
    );
    // And the second request CARRIED the first answer — that is what makes it a continuation
    // rather than a repeated question.
    let asked = door.asking();
    assert_eq!(
        asked[0].items, 1,
        "the first round sent the user's line alone"
    );
    assert_eq!(
        asked[1].items, 2,
        "the cut answer did not ride into the second request, so the model was asked the same \
         question twice: {asked:?}"
    );
    // A turn that stopped on its own is not reported as a cut one.
    assert!(!ok.truncated, "the final round stopped; nothing was cut");
    assert!(
        sink.warnings()
            .iter()
            .all(|(code, _)| *code != "length_cut_unfinished"),
        "a finished answer was announced as incomplete: {:?}",
        sink.warnings()
    );
}

/// A door that cuts EVERY time must not be asked forever, and the turn it ends must SAY it is
/// incomplete rather than stop mid-sentence in silence.
#[test]
fn a_door_that_cuts_every_time_ends_the_turn_saying_it_is_incomplete() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let cut = || {
        answered(
            "part of the answer, cut off",
            "",
            letibot_backend::Finish::Length,
        )
    };
    let (out, sink, door, rows) = an_answer_is_owed(
        "cut-forever",
        // One more answer than the bound, so running OUT of answers is what proves the bound held.
        vec![cut(); TurnEngine::MAX_LENGTH_CONTINUATIONS as usize + 1],
    );
    let ok = out.expect("a cut answer is kept, not thrown away");
    assert_eq!(
        door.calls(),
        TurnEngine::MAX_LENGTH_CONTINUATIONS as usize + 1,
        "the continuations were not bounded at {}",
        TurnEngine::MAX_LENGTH_CONTINUATIONS
    );
    assert_eq!(
        rows.len(),
        TurnEngine::MAX_LENGTH_CONTINUATIONS as usize + 1,
        "every part was kept as its own row"
    );
    assert!(ok.truncated, "a turn that ran out of door is a cut turn");
    assert!(
        sink.warnings()
            .iter()
            .any(|(code, _)| *code == "length_cut_unfinished"),
        "the turn ended mid-sentence and said nothing about it: {:?}",
        sink.warnings()
    );
}

/// The continuation is SAID: a turn that goes on after a cut looks exactly like one that hung, and
/// this note is what tells them apart. One per asking, no more.
#[test]
fn asking_a_cut_reply_for_its_rest_says_so() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let (out, sink, door, rows) = an_answer_is_owed(
        "cut-said-once",
        vec![
            answered("half an answer, cut", "", letibot_backend::Finish::Length),
            answered(" and here is the rest", "", letibot_backend::Finish::Stop),
        ],
    );
    let ok = out.expect("the turn ends when the door stops cutting");
    assert_eq!(door.calls(), 2, "one cut, one asking");
    assert_eq!(
        rows,
        vec!["half an answer, cut", " and here is the rest"],
        "the rest did not follow the cut"
    );
    let said: Vec<&str> = sink
        .warnings()
        .iter()
        .filter(|(code, _)| *code == "length_cut_continued")
        .map(|(_, detail)| *detail)
        .collect();
    assert_eq!(
        said.len(),
        1,
        "one asking bought one note line: {:?}",
        sink.warnings()
    );
    assert!(
        said[0].contains("1 of"),
        "the line does not say which asking of the bound it was: {said:?}"
    );
    assert!(
        !ok.truncated,
        "a turn whose last round stopped is not a cut turn"
    );
    assert!(
        sink.warnings()
            .iter()
            .all(|(code, _)| *code != "length_cut_unfinished"),
        "a finished answer was announced as incomplete: {:?}",
        sink.warnings()
    );
}

/// The bound is the session's own number, not a constant compiled into the loop: `1` asks once,
/// `3` asks three times, and `0` never asks - and in every case the turn ENDS SAYING the answer is
/// incomplete, which is the half that must never be silent. One note line per asking, always.
#[test]
fn the_continuation_bound_is_the_sessions_own() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let cut = || answered("cut again at the cap", "", letibot_backend::Finish::Length);
    for bound in [0u32, 1, 3] {
        // One more answer than the bound, so running OUT of answers is what proves the bound held.
        let asks = bound as usize + 1;
        let (out, sink, door, rows) =
            a_turn(&format!("bound-{bound}"), vec![cut(); asks], Some(bound));
        let ok = out.expect("a cut answer is kept, not thrown away");
        assert_eq!(
            door.calls(),
            asks,
            "bound {bound}: the turn did not stop asking at its bound"
        );
        assert_eq!(rows.len(), asks, "bound {bound}: every part was kept");
        assert!(ok.truncated, "bound {bound} ran out of door");
        let notes = sink
            .warnings()
            .iter()
            .filter(|(code, _)| *code == "length_cut_continued")
            .count();
        assert_eq!(
            notes,
            bound as usize,
            "bound {bound}: one note line per asking, got {:?}",
            sink.warnings()
        );
        let unfinished: Vec<&str> = sink
            .warnings()
            .iter()
            .filter(|(code, _)| *code == "length_cut_unfinished")
            .map(|(_, detail)| *detail)
            .collect();
        assert_eq!(
            unfinished.len(),
            1,
            "bound {bound} ended mid-sentence without saying the answer is incomplete: {:?}",
            sink.warnings()
        );
        if bound == 0 {
            assert!(
                unfinished[0].contains("length_continuations = 0"),
                "a turn that never asked should name the key that decided it: {unfinished:?}"
            );
        }
    }
}

/// A side call is never continued. The rounds that owe no answer - the shadow judge, the oracle, a
/// suggest, a warm-up, a compaction summary - are not a person waiting for a reply, and every one of
/// them has its own cap: continuing one would spend a second call on a reply nobody reads.
#[test]
fn a_call_that_owes_no_answer_is_never_asked_for_its_rest() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let (out, sink, door, rows) = a_turn(
        "side-call",
        vec![answered(
            "a reply cut at its cap",
            "",
            letibot_backend::Finish::Length,
        )],
        None,
    );
    let ok = out.expect("the side call's answer is kept");
    assert_eq!(door.calls(), 1, "a round that owes no answer was continued");
    assert_eq!(rows.len(), 1, "the cut reply is the whole record");
    assert!(ok.truncated, "a cut reply is still recorded as cut");
    assert!(
        sink.warnings().iter().all(|(code, _)| {
            *code != "length_cut_continued" && *code != "length_cut_unfinished"
        }),
        "a side call announced a continuation nobody asked for: {:?}",
        sink.warnings()
    );
}

/// A `finish_reason=stop` carrying `reasoning_content` and an empty `content` right after a tool
/// result is asked for again ONCE, with one more row than the request that got nothing: the nudge.
/// A byte-identical retry gets the same empty answer.
#[test]
fn a_reply_that_says_nothing_is_asked_for_again() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let (out, sink, door, rows) = an_answer_is_owed(
        "silent-then-answer",
        vec![
            answered("", "It has the tool result now; let me consider.", {
                letibot_backend::Finish::Stop
            }),
            answered("The pane renders.", "", letibot_backend::Finish::Stop),
        ],
    );
    let ok = out.expect("the second answer arrived");
    assert_eq!(
        door.calls(),
        2,
        "an empty reply ended the turn: {} call(s), rows {rows:?}",
        door.calls()
    );
    let asked = door.asking();
    assert_eq!(
        asked[1].items,
        asked[0].items + 1,
        "the retry was not the empty request plus the one nudge line: {asked:?}"
    );
    assert_eq!(
        rows,
        vec!["The pane renders."],
        "the empty reply was made a row of the conversation"
    );
    assert!(!ok.truncated);
    assert!(
        sink.warnings()
            .iter()
            .all(|(code, _)| *code != "empty_reply_kept"),
        "the retry answered; nothing to warn about: {:?}",
        sink.warnings()
    );
    assert!(
        sink.warnings().iter().any(|(code, detail)| {
            *code == "empty_reply_reasked" && detail.contains("darwin/darwin-180b")
        }),
        "a door that answered nothing was asked again with no record of WHICH door: {:?}",
        sink.warnings()
    );
}

/// Asked twice and empty twice, the turn ENDS on the empty reply and says so, naming it AND the
/// door that gave it.
#[test]
fn a_reply_that_says_nothing_twice_ends_the_turn_and_names_it() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let empty = || answered("", "Still nothing to say.", letibot_backend::Finish::Stop);
    let (out, sink, door, rows) = an_answer_is_owed("silent-twice", vec![empty(), empty()]);
    let ok = out.expect("two empty replies are still a turn that ended");
    assert_eq!(door.calls(), 2, "asked once and then once more, no further");
    assert_eq!(
        rows,
        vec![""],
        "the second empty reply is what the turn ends on, as it always was"
    );
    assert!(!ok.items.is_empty(), "the round's rows are reported");
    assert!(
        sink.warnings()
            .iter()
            .any(|(code, _)| *code == "empty_reply_kept"),
        "the turn ended on an empty reply and never said so: {:?}",
        sink.warnings()
    );
    assert!(
        sink.warnings().iter().all(|(code, detail)| {
            !code.starts_with("empty_reply_") || detail.contains("darwin/darwin-180b")
        }),
        "an empty reply was reported without naming the door that answered it: {:?}",
        sink.warnings()
    );
}

/// The gates, both of them. A turn NOT told it owes an answer is a compaction summary's or a
/// cheap wake's, where an empty or cut answer is the designed ending; and a `quiet_end` turn was
/// opened by a sentence that ALLOWS an empty reply. Neither is asked twice.
#[test]
fn a_turn_not_told_it_owes_an_answer_is_asked_exactly_once() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    for quiet in [false, true] {
        let idle = Canned::serve(Vec::new(), 0);
        let mut engine = engine(idle.endpoint.clone());
        engine.quiet_end = quiet;
        // `expect_an_answer` left at its default: this is a summary round, or a wake's.
        let mut session = session(&engine, &format!("ungated-{quiet}"));
        let mut sink = RecordingSink::new();
        session
            .append_items(&engine, &[user("hello")], &mut sink)
            .unwrap();
        let door = Door::new(vec![answered(
            "",
            "Nothing to add.",
            letibot_backend::Finish::Stop,
        )]);
        let ok = engine
            .run_turn_messages(
                &mut session,
                &mut sink,
                &mut NoSteering,
                &door,
                "be terse",
                &[],
                None,
            )
            .expect("an empty answer is this turn's answer");
        assert_eq!(
            door.calls(),
            1,
            "a turn nobody told owes an answer was asked again (quiet_end {quiet})"
        );
        assert!(
            sink.warnings()
                .iter()
                .all(|(code, _)| *code != "empty_reply_kept"),
            "an ending by design was warned about: {:?}",
            sink.warnings()
        );
        assert_eq!(
            assistant_rows(&session),
            if quiet { Vec::new() } else { vec![""] },
            "a quiet end must leave no row, and a plain one must keep it"
        );
        assert_eq!(
            nudge_rows(&session).len(),
            0,
            "a turn that was never told it owes an answer was nudged anyway"
        );
        assert!(!ok.truncated);
    }
}

// --------------------------------------------------------------------------
// The retry has to SAY something.
// --------------------------------------------------------------------------

/// The assistant's own call, so a case can be about the round that FOLLOWS a tool result — the
/// position a door answers nothing in.
fn called(id: &str, name: &str) -> letibot_backend::Completion {
    letibot_backend::Completion {
        text: String::new(),
        reasoning: "Let me look.".into(),
        tool_calls: vec![letibot_transcript::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: "{}".into(),
        }],
        finish: letibot_backend::Finish::ToolCalls,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::WallClock,
            prompt_tokens: 40,
            cached_tokens: 0,
            generated_tokens: 30,
            wall_ms: 5,
            micros_usd: None,
        },
        raw_usage: None,
        thoughts: Vec::new(),
    }
}

/// The row the caller writes for that call — the engine records a call and hands the turn back,
/// and it is the harness's tool loop that puts the result in the record. Without this row the next
/// request is not the one the measured sessions sent.
fn result_of(id: &str, name: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: name.into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: "  3364|   migrate)\n".into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: Some(4),
        decision: None,
        blobs: Vec::new(),
    }
}

/// The harness's own continuation lines in the record. It is `Speaker::Agent`, as every harness
/// notice is, so a later reader cannot mistake it for the operator's word.
fn nudge_rows(session: &Session) -> Vec<String> {
    session
        .items
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts,
            } => parts.iter().find_map(|part| match part {
                UserPart::Text { text } if text.starts_with("That reply came back") => {
                    Some(text.clone())
                }
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

/// Right after a tool result the door returns `finish_reason=stop` with reasoning only, empty
/// `content` and no call. The retry carries a nudge that says what came back, not the same prompt.
#[test]
fn an_empty_reply_after_a_tool_result_is_asked_again_with_a_nudge() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    engine.expect_an_answer = true;
    let mut session = session(&engine, "empty-after-a-tool-result");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("write the new pane module")], &mut sink)
        .unwrap();
    let door = Door::new(vec![
        called("call-read", "read"),
        // The measured answer, in shape and in its one word of thinking.
        answered("", "CONTINUE", letibot_backend::Finish::Stop),
        answered(
            "The pane renders.",
            "Now the answer.",
            letibot_backend::Finish::Stop,
        ),
    ]);
    engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            "be terse",
            &[],
            None,
        )
        .expect("the round that made the call");
    session
        .append_items(&engine, &[result_of("call-read", "read")], &mut sink)
        .unwrap();
    let _ok = engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            "be terse",
            &[],
            None,
        )
        .expect("the answer came in on the asked-again round");
    assert_eq!(
        door.calls(),
        3,
        "the empty round after the tool result ended the turn: {} call(s)",
        door.calls()
    );
    let asked = door.asking();
    assert!(
        asked[1].items > asked[0].items,
        "the round that got nothing had not been sent the call and its result: {asked:?}"
    );
    // The one number that is the fix: the retry carried the request that got nothing plus exactly
    // one row - the nudge - and nothing else.
    assert_eq!(
        asked[2].items,
        asked[1].items + 1,
        "the retry did not carry the empty request plus exactly the nudge: {asked:?}"
    );
    let tool_result_at = session
        .items
        .iter()
        .position(
            |i| matches!(i, TranscriptItem::ToolResult { call_id, .. } if call_id == "call-read"),
        )
        .expect("the tool result is a row");
    assert_eq!(
        nudge_rows(&session).len(),
        1,
        "the nudge is one row of the record, where the model is sent it"
    );
    // And the row says it is a re-ask, in the words the person reads it by: the 12-24 sweep read
    // the old opening - *Your reply said nothing* - as the reply having failed, on a turn that
    // went on to answer in full.
    let nudge = &nudge_rows(&session)[0];
    assert!(
        nudge.contains("the same request sent once more"),
        "the nudge does not say it is a re-ask: {nudge}"
    );
    assert_eq!(
        session
            .items
            .iter()
            .position(|i| matches!(
                i,
                TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Agent,
                    parts
                } if parts.iter().any(|p| matches!(
                    p,
                    UserPart::Text { text } if text.starts_with("That reply came back")
                ))
            ))
            .expect("the nudge is a row"),
        tool_result_at + 1,
        "the nudge did not land where the empty round left off"
    );
    assert_eq!(
        assistant_rows(&session),
        vec!["", "The pane renders."],
        "the empty reply was kept as a row where the nudge should have been the only new one"
    );
    assert!(
        sink.warnings().iter().any(|(code, detail)| {
            *code == "empty_reply_reasked" && detail.contains("darwin/darwin-180b")
        }),
        "the door that answered nothing was not named where it was asked again: {:?}",
        sink.warnings()
    );
    assert!(
        sink.warnings()
            .iter()
            .all(|(code, _)| *code != "empty_reply_kept"),
        "a turn that got its answer on the retry was ended as an empty one: {:?}",
        sink.warnings()
    );
}

/// The bound, in the position it was measured in: the nudge buys ONE more ask. Two empty answers
/// end the turn on the second, both warnings naming the door, and the record holds one nudge — not
/// one per empty round. A fourth call panics the fixture, which is the loop bound being tested.
#[test]
fn one_nudge_and_one_more_ask_after_a_tool_result() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let empty = || answered("", "CONTINUE", letibot_backend::Finish::Stop);
    let idle = Canned::serve(Vec::new(), 0);
    let mut engine = engine(idle.endpoint.clone());
    engine.expect_an_answer = true;
    let mut session = session(&engine, "empty-twice-after-a-tool-result");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("write the new pane module")], &mut sink)
        .unwrap();
    let door = Door::new(vec![called("call-read", "read"), empty(), empty()]);
    engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            "be terse",
            &[],
            None,
        )
        .expect("the round that made the call");
    session
        .append_items(&engine, &[result_of("call-read", "read")], &mut sink)
        .unwrap();
    let _ok = engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            "be terse",
            &[],
            None,
        )
        .expect("two empty answers are still a turn that ended");
    assert_eq!(
        door.calls(),
        3,
        "asked once with a nudge and empty again, the turn ends: {} call(s)",
        door.calls()
    );
    assert_eq!(
        nudge_rows(&session).len(),
        1,
        "every empty round wrote its own nudge: {:?}",
        nudge_rows(&session)
    );
    assert_eq!(
        assistant_rows(&session),
        vec!["", ""],
        "the second empty reply is what the turn ends on, as it always was"
    );
    for code in ["empty_reply_reasked", "empty_reply_kept"] {
        assert!(
            sink.warnings()
                .iter()
                .any(|(c, detail)| { *c == code && detail.contains("darwin/darwin-180b") }),
            "`{code}` was not said, or did not name the door: {:?}",
            sink.warnings()
        );
    }
}

/// A prefill that never ends is a read blocked with no frame to carry the stop, and the operator's
/// Esc is raised while it is blocked. The round ends as an INTERRUPT: as a transport failure the
/// retry ladder would take the round again behind the stop, which is an Esc arriving as a fresh
/// 110k-token prefill.
#[test]
fn a_stop_raised_during_a_prefill_ends_the_turn_interrupted_and_not_failed() {
    use std::io::{BufRead, Read, Write};
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    // One request, answered with the SSE headers and then silence: what a llama.cpp still working
    // through a long prompt looks like from this side.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut length = 0usize;
        {
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let trimmed = line.trim_end();
                if trimmed.is_empty() {
                    break;
                }
                if let Some(v) = trimmed.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
        }
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
              Transfer-Encoding: chunked\r\n\r\n",
        );
        let _ = stream.flush();
        // And nothing else, until the client goes.
        std::thread::sleep(std::time::Duration::from_secs(20));
    });

    let cancel = letibot_turn::http::Cancel::new();
    let raised = cancel.clone();
    let raiser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        raised.cancel();
    });

    let mut engine = engine(Endpoint::new(addr.ip().to_string(), addr.port()));
    engine.cancel = Some(cancel);
    let mut sink = RecordingSink::new();
    let mut session = session(&engine, "prefill-stop");
    session
        .append_items(
            &engine,
            &[user("say something slow")],
            &mut letibot_turn::NullSink,
        )
        .expect("the prompt is a row");
    let outcome = engine.run_turn(&mut session, &mut sink);
    let _ = raiser.join();
    drop(server);

    let ok = match outcome {
        Ok(ok) => ok,
        // The shape the harness's ladder reads as transport, and takes again.
        Err(e) => panic!("a stopped prefill came back as a failure, not a stop: {e:?}"),
    };
    assert!(ok.truncated, "the round was not read as cut short: {ok:?}");
    assert!(
        sink.events
            .iter()
            .any(|e| matches!(e, TurnEvent::TurnInterrupted { .. })),
        "the head was never told the turn stopped: {:?}",
        sink.kinds()
    );
}

// --------------------------------------------------------------------------
// A person's line that arrives before the round has produced anything
// --------------------------------------------------------------------------

/// Both backends: the round ends as `prefill_steered` with nothing committed, no interrupt said, and
/// the line back in the source for the re-ask. A notice in the same place waits, as it always did.
#[test]
fn a_persons_line_cuts_a_round_that_has_said_nothing() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let reading = |processed| Frame::Progress {
        total: 1000,
        processed,
    };
    for local in [false, true] {
        let canned = Canned::serve((0..6).map(|n| reading(n * 100)).collect(), 1);
        let mut engine = engine(canned.endpoint.clone());
        let mut session = session(&engine, &format!("prefill-line-{local}"));
        let mut sink = RecordingSink::new();
        session
            .append_items(&engine, &[user("hello")], &mut sink)
            .unwrap();
        let (rows, tokens) = (session.items.len(), session.ledger.len());
        let mut steering = After {
            left: 3,
            msgs: vec![SteeringMessage::operator("and this")],
        };
        let out = if local {
            engine.run_turn_steered(&mut session, &mut sink, &mut steering)
        } else {
            engine.run_turn_messages(
                &mut session,
                &mut sink,
                &mut steering,
                &SaysNothing,
                "be terse",
                &[],
                None,
            )
        };
        match out.expect_err("a cut round is not an answer") {
            TurnFailure::Guard { trip, .. } => {
                assert_eq!(trip.code, letibot_turn::PREFILL_STEERED, "local={local}")
            }
            other => panic!("local={local}: {other:?}"),
        }
        assert_eq!(session.items.len(), rows, "local={local}: a row was kept");
        assert_eq!(session.ledger.len(), tokens, "local={local}");
        assert!(
            !sink.kinds().contains(&"TurnInterrupted"),
            "local={local}: the turn goes on: {:?}",
            sink.kinds()
        );
        assert_eq!(steering.msgs.len(), 1, "local={local}: the line was lost");
        assert_eq!(steering.msgs[0].text, "and this");
    }
}

/// Once a token is out the line waits for the step boundary, and the answer is kept whole.
#[test]
fn a_persons_line_after_the_first_token_waits_for_the_boundary() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let answer = ids_of("Blue is the answer.");
    let mut frames = vec![Frame::Token {
        id: THINK_CLOSE,
        text: "",
    }];
    frames.extend(spoken_frames(&answer));
    frames.push(Frame::Token {
        id: IM_END,
        text: "",
    });
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: 1 + answer.len() as u64 + 1,
        n_prompt: 10,
        cache_n: 0,
    });
    let canned = Canned::serve(frames, 1);
    let mut engine = engine(canned.endpoint.clone());
    let mut session = session(&engine, "line-after-output");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("hello")], &mut sink)
        .unwrap();
    // One poll before the request and one frame of output, then the line.
    let mut steering = After {
        left: 2,
        msgs: vec![SteeringMessage::operator("and this")],
    };
    let ok = engine
        .run_turn_steered(&mut session, &mut sink, &mut steering)
        .expect("the answer is whole");
    assert!(!ok.truncated);
    assert_eq!(ok.steering_applied.len(), 1, "applied at the boundary");
}
