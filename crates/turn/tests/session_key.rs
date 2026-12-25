//! The token-id `/completion` request names its session, on both halves of the wire: the
//! `X-Session-Id` header and the body's `prompt_cache_key`. The value is the SESSION's, so a router
//! in front of several instances of the same weights keeps the conversation where its prefix is -
//! and a request with no session behind it (the fit probe) sends neither, which is the wire every
//! request had before.

mod support {
    pub mod canned;
    pub mod chatml;
}

use letibot_backend::BackendCaps;
use letibot_dialect::StablePrefix;
use letibot_tokencore::Vocab;
use letibot_transcript::{TranscriptItem, UserPart};
use letibot_turn::{RecordingSink, TurnEngine};

use support::canned::{Canned, Frame};
use support::chatml::{ChatMlParser, ChatMlRenderer};

/// Qwen's `<|im_end|>` and `</think>`, so the canned answer closes the reasoning block and ends
/// the turn.
const IM_END: u32 = 248046;
const THINK_CLOSE: u32 = 248069;

/// The vocabulary the engine tokenizes with, loaded once for this binary.
fn vocab() -> std::sync::Arc<Vocab> {
    static VOCAB: std::sync::OnceLock<std::sync::Arc<Vocab>> = std::sync::OnceLock::new();
    VOCAB
        .get_or_init(|| {
            let p = letibot_tokencore::apparatus::gguf_path();
            assert!(p.is_file(), "no vocabulary GGUF at {}", p.display());
            std::sync::Arc::new(letibot_llama::load(&p).expect("the vocabulary must load"))
        })
        .clone()
}

fn engine(endpoint: letibot_turn::Endpoint) -> TurnEngine {
    TurnEngine::new(
        vocab(),
        std::sync::Arc::new(ChatMlRenderer::default()),
        std::sync::Arc::new(ChatMlParser),
        endpoint,
        BackendCaps::OWN_SERVER,
        "canned",
        serde_json::json!({}),
    )
    .expect("the fixture dialect resolves against Qwen's vocabulary")
}

/// A closed reasoning block, then the answer: the generation prompt opens `<think>`, so a turn
/// that answers has to close it first or it is committed as an unfinished thought.
fn frames() -> Vec<Frame> {
    let answer = vocab().tokenize_text("dog").expect("the word tokenizes");
    let mut frames = vec![Frame::Token {
        id: THINK_CLOSE,
        text: "",
    }];
    frames.extend(answer.iter().map(|id| Frame::Token { id: *id, text: "" }));
    frames.push(Frame::Token {
        id: IM_END,
        text: "",
    });
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: answer.len() as u64 + 2,
        n_prompt: 8,
        cache_n: 0,
    });
    frames
}

/// One turn through `engine`, so the request it made is on the server's record.
fn one_turn(engine: &mut TurnEngine) {
    let prefix = StablePrefix {
        system: "be terse".into(),
        tools_json: vec![],
    };
    let mut session = engine.open("s-key#t0", &prefix).expect("a session");
    let mut sink = RecordingSink::new();
    session
        .append_items(
            engine,
            &[TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![UserPart::Text {
                    text: "and the other one".into(),
                }],
            }],
            &mut sink,
        )
        .expect("the item lands");
    engine.run_turn(&mut session, &mut sink).expect("the turn");
}

/// The header, or `None`: the request's head, one line per header.
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

#[test]
fn a_completion_request_names_the_session_it_belongs_to() {
    // The box's vocabulary, through the apparatus: a GGUF this build cannot load is said and
    // skipped, not a panic in the fixture's first tokenization.
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let canned = Canned::serve(frames(), 4);
    // Two sessions of the same engine shape, and the same session again - what a restart of a
    // daemon and a compaction of one conversation each make of the request.
    for session in ["s-alpha", "s-beta", "s-alpha"] {
        one_turn(&mut engine(canned.endpoint.clone()).with_session(session));
    }
    // And the engine nobody told: the fit probe, which sends what every request sent before.
    one_turn(&mut engine(canned.endpoint.clone()));

    let heads = canned.request_heads();
    let bodies = canned.request_bodies();
    assert_eq!(heads.len(), 4, "one request per turn");
    assert_eq!(
        header(&heads[0], "X-Session-Id"),
        Some("s-alpha"),
        "the header names the session: {}",
        heads[0]
    );
    let body: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(
        body["prompt_cache_key"], "s-alpha",
        "and the body carries the same value the router reads: {body}"
    );
    assert_eq!(
        body["cache_prompt"], true,
        "llama.cpp's own field is untouched"
    );

    let beta: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert_eq!(beta["prompt_cache_key"], "s-beta");
    assert_ne!(
        beta["prompt_cache_key"], body["prompt_cache_key"],
        "two conversations are two keys"
    );

    let again: serde_json::Value = serde_json::from_slice(&bodies[2]).unwrap();
    assert_eq!(
        again["prompt_cache_key"], body["prompt_cache_key"],
        "the same session's next request is the same key"
    );

    // The engine no session owns sends neither half: a field the caller never asked for is a field
    // the server did not get before this change.
    assert_eq!(
        header(&heads[3], "X-Session-Id"),
        None,
        "no session, no header: {}",
        heads[3]
    );
    let plain: serde_json::Value = serde_json::from_slice(&bodies[3]).unwrap();
    assert!(
        plain.get("prompt_cache_key").is_none(),
        "and no key in the body: {plain}"
    );
}
