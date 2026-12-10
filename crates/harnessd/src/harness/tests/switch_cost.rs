//! R514: a switch to a door this session has never been sent to says what it costs - the whole
//! prompt is a cold prefill there. The claim rests on what this daemon knows (which doors it has
//! sent this session's prompt to), never on a guess about a vendor's cache, so a door that has
//! carried this session says nothing.

use super::*;

/// A store and a providers file of this test's own: two doors on two authorities, so "a door that
/// has not seen this prompt" is a fact about the HOST and not about a shared URL. Nothing listens on
/// either port - no test here makes a model call, and the cost line is about the switch.
fn scratch(tag: &str) -> (std::path::PathBuf, Config) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("switch-cost-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [glm-coding]\nkey = \"k\"\nurl = \"http://127.0.0.1:7/v1/chat/completions\"\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = format!("s-switch-cost-{tag}");
    at_always_ask(&mut cfg);
    cfg.web_search = None;
    cfg.providers_file = Some(file);
    cfg.store = Some(dir.join("sessions.db"));
    (dir, cfg)
}

fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    Harness::open(&parts, cfg.clone(), Hub::new(cfg.session_id.clone())).expect("the session opens")
}

/// What the door that answered last reported this conversation as: 676,847 tokens, the count the
/// operator's own session carried when the switch went wrong (mac1 #4532).
fn measured(h: &mut Harness) {
    h.reported = Some(ReportedUsage {
        transcript: h.session.transcript_id.clone(),
        ledger: h.session.ledger.len() as u64,
        tokens: 676_847,
    });
}

/// A door this session has never been sent to is cold, and the sentence says why in terms of the one
/// fact this daemon holds.
#[test]
fn a_switch_to_a_door_that_has_never_seen_this_prompt_says_what_the_prefill_costs() {
    let (_dir, cfg) = scratch("cold");
    let mut h = open(&cfg);
    measured(&mut h);
    let reply = h.apply_a_models_line("models glm-coding/glm-5.4");
    assert!(reply.ok, "the switch was refused: {:?}", reply.lines);
    let text = reply.lines.join("\n");
    assert!(
        text.contains("676,847 tokens go to glm-coding/glm-5.4 uncached"),
        "the cost is on the switch's own line: {text}"
    );
    assert!(
        text.contains("no request of this session has gone to 127.0.0.1:7"),
        "and the reason is what this daemon knows, not a guess at the vendor: {text}"
    );
}

/// A door this session HAS been sent to gets no such claim: it may hold the prefix and it may have
/// dropped it, and the sentence may not say either.
#[test]
fn a_switch_to_a_door_this_session_has_been_sent_to_says_nothing_about_a_cache() {
    let (_dir, cfg) = scratch("warm");
    let mut h = open(&cfg);
    measured(&mut h);
    // The prompt has gone to that door before: `announce_first_byte` is the only writer, and it
    // writes where a round goes out.
    h.doors_sent.insert("127.0.0.1:7".to_string());
    let reply = h.apply_a_models_line("models glm-coding/glm-5.4");
    assert!(reply.ok, "the switch was refused: {:?}", reply.lines);
    let text = reply.lines.join("\n");
    assert!(
        !text.contains("uncached") && !text.contains("cold prefill"),
        "a door that has carried this session is not called cold: {text}"
    );
}
