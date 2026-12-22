//! R705: doors that cannot hold the conversation. A session grown on a wide model and moved to a
//! narrow one - 526k resident tokens onto a 262144-token door in the field - died at the context
//! wall every turn for hours, each death claiming "A compaction was ATTEMPTED". The move is asked
//! BEFORE it is made: the `[fallback]` list skips a name whose catalogue window cannot hold the
//! conversation plus its headroom, and an explicit switch to such a door is refused with both
//! numbers and the manual path (`/compact` first, or `/models X on-compaction`).

use super::*;

/// Three doors on a dead port, so nothing sends and only the windows matter: one the fixture's
/// conversation fits with room to spare, one its message zero alone outgrows, and one wider
/// still, to show the guard reads the number rather than banning the move.
const DOORS: &str = "\
[provider.wide]
protocol = \"chat-completions\"
url = \"http://127.0.0.1:9/v1/chat/completions\"
key = \"k\"
model = \"wide-model\"
window = 1048576

[provider.narrow]
protocol = \"chat-completions\"
url = \"http://127.0.0.1:9/v1/chat/completions\"
key = \"k\"
model = \"narrow-model\"
window = 2048

[provider.wider]
protocol = \"chat-completions\"
url = \"http://127.0.0.1:9/v1/chat/completions\"
key = \"k\"
model = \"wider-model\"
window = 4194304
";

fn on(name: &str, model: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(model.into()),
        api_key: None,
        thinking: false,
    }
}

/// A metered session on the wide door. Its message zero alone is thousands of tokens in any
/// vocabulary this box composes, which is what makes `narrow` too small without the test
/// counting anything itself.
fn opened_on_wide(session: &str, tag: &str) -> (Harness, OwnBox) {
    let bx = OwnBox::new(tag, DOORS);
    let mut cfg = Config::for_this_box(bx.workspace());
    cfg.session_id = session.into();
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(bx.providers().to_path_buf());
    cfg.web_search = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(&parts, cfg, Hub::new(session)).expect("the session opens");
    h.set_provider(Some(on("wide", "wide-model")))
        .expect("the wide door is one this conversation fits");
    (h, bx)
}

/// The guard's own arithmetic, at the door the wall would move to: the refusal is about the
/// window, so a door whose window is unknown is left alone - the catalogue's silence is not a
/// number to refuse by.
#[test]
fn a_fallback_name_whose_window_cannot_hold_the_conversation_is_skipped_with_its_numbers() {
    let (mut h, _bx) = opened_on_wide("s-r705-fallback", "r705-fallback");
    h.cfg.fallback = vec!["narrow/narrow-model".into()];
    let e = letibot_turn::HttpError::Status {
        code: 429,
        body: r#"{"error":{"message":"Too Many Requests","type":"rate_limit_error"}}"#.into(),
        retry_after: None,
    };
    let mut tried = Vec::new();
    let moved = h.fall_back_from(&e, &mut tried);
    assert!(
        moved.is_none(),
        "the narrow door's 2048-token window cannot hold this conversation, and a fallback \
         into that wall is no way out; it moved there anyway: {moved:?}"
    );
    assert!(
        tried.is_empty(),
        "a skipped name was also marked tried: {tried:?}"
    );
    let skips: Vec<String> = h
        .hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::event::SessionEvent::Warning { code, detail, .. }
                if code == "model_fallback_skip" =>
            {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(skips.len(), 1, "the skip is said once, by name: {skips:?}");
    assert!(
        skips[0].contains("2048") && skips[0].contains("window"),
        "the skip carries the window it cannot fit: {}",
        skips[0]
    );
    assert_eq!(
        h.model_name(),
        "wide/wide-model",
        "with no name left that fits, the session stayed where it was"
    );
}

/// The operator's own `/models` line: refused with the two numbers, with nothing changed, and
/// with the manual path named - the fold is not applied on the quiet, because the move usually
/// comes from a door that is dying, where a pre-fold could not run either.
#[test]
fn a_switch_to_a_door_whose_window_cannot_hold_the_conversation_is_refused_with_its_numbers() {
    let (mut h, _bx) = opened_on_wide("s-r705-switch", "r705-switch");
    match h.set_provider(Some(on("narrow", "narrow-model"))) {
        Ok(line) => panic!(
            "this conversation outgrows the narrow door's 2048-token window; the switch was \
             taken anyway: {line}"
        ),
        Err(e) => {
            let said = e.to_string();
            assert!(
                said.contains("2048"),
                "the refusal names the window: {said}"
            );
            assert!(said.contains("/compact"), "and the manual path: {said}");
            assert!(
                said.contains("on-compaction"),
                "and the fold-timed switch that stays available: {said}"
            );
        }
    }
    assert_eq!(
        h.model_name(),
        "wide/wide-model",
        "a refused switch changes nothing"
    );
    assert_eq!(h.config().context_window, Some(1_048_576));
    // The guard is about the number, not a ban: a door whose window holds it is taken as before.
    h.set_provider(Some(on("wider", "wider-model")))
        .expect("the wider door fits and the guard is silent about it");
    assert_eq!(h.config().context_window, Some(4_194_304));
}
