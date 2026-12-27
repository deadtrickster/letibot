//! Doors that cannot hold the conversation, on a dead port: a move there folds first, and with no
//! door answering the fold the move is refused with both numbers. A `[fallback]` name that needs a
//! fold is skipped once such a fold has failed for the session, so it is not retried every turn.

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
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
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
fn a_fallback_name_whose_fold_already_failed_is_skipped_with_its_numbers() {
    let (mut h, _bx) = opened_on_wide("s-r705-fallback", "r705-fallback");
    h.move_fold_failed = true;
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

/// A switch no door can fold for is refused with the two numbers, and nothing changes.
#[test]
fn a_switch_to_a_smaller_window_no_door_can_fold_for_is_refused_with_its_numbers() {
    let (mut h, bx) = opened_on_wide("s-r705-switch", "r705-switch");
    // Room for the head and nothing else, so the refusal is the fold's and not the head's.
    let window = h.head_tokens() + 1;
    let narrow = DOORS.replace("window = 2048", &format!("window = {window}"));
    std::fs::write(bx.providers(), narrow).unwrap();
    let file = bx.workspace().join("leticode.toml");
    std::fs::write(&file, "[sessions]\nmin_work_tokens = 0\n").unwrap();
    h.cfg.leticode = crate::leticode_config::LeticodeConfig::load(&file).unwrap();
    match h.set_provider(Some(on("narrow", "narrow-model"))) {
        Ok(line) => panic!(
            "this conversation outgrows the narrow door's {window}-token window and no door \
             answers a fold; the switch was taken anyway: {line}"
        ),
        Err(e) => {
            let said = e.to_string();
            assert!(
                said.contains(&format!("window is {window}")) && said.contains("holds about"),
                "the refusal names both numbers: {said}"
            );
        }
    }
    assert!(h.move_fold_failed, "the failed fold is remembered");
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
