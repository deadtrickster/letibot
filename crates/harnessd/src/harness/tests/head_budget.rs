//! A door whose window cannot hold the prompt head and a working budget is refused by name, with
//! both numbers: a child's first turn sends nothing, and a model switch changes nothing.

use super::*;

type Sent = Arc<std::sync::atomic::AtomicUsize>;

struct Answers(Sent);

impl letibot_backend::MessagesBackend for Answers {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "fleet"
    }
    fn model(&self) -> &str {
        "fleet-180b"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(letibot_backend::Completion {
            text: "done".into(),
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

const DEFAULT_ROOM: u64 = 16_384;

fn door(name: &str, window: u64) -> String {
    format!(
        "[provider.{name}]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"{name}-model\"\nwindow = {window}\n\n"
    )
}

fn on(name: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(format!("{name}-model")),
        api_key: None,
        thinking: false,
    }
}

/// A session opened on a fake door, and the count of requests that door was sent.
fn opened(tag: &str, doors: &str, shape: impl FnOnce(&mut Config)) -> (Harness, Sent, OwnBox) {
    let bx = OwnBox::new(tag, doors);
    let mut cfg = Config::for_this_box(bx.workspace());
    cfg.session_id = format!("s-{tag}");
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(bx.providers().to_path_buf());
    cfg.web_search = None;
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    shape(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let sent = Sent::default();
    h.provider = Some(Box::new(Answers(sent.clone())));
    (h, sent, bx)
}

fn child(cfg: &mut Config) {
    cfg.parent_session_id = Some("s-head-budget-parent".into());
}

fn names_both(said: &str, head: u64, window: u64) {
    for want in [
        head.to_string(),
        window.to_string(),
        DEFAULT_ROOM.to_string(),
    ] {
        assert!(said.contains(&want), "the refusal names {want}: {said}");
    }
}

#[test]
fn a_child_on_a_window_its_head_fills_is_refused_before_anything_is_sent() {
    let (mut h, sent, _bx) = opened("hb-child", "", child);
    let head = h.head_tokens();
    let window = head + DEFAULT_ROOM - 1;
    h.cfg.context_window = Some(window);
    let said = h
        .submit_operator("the brief")
        .expect_err("a window one token short of the head and the budget is refused")
        .to_string();
    names_both(&said, head, window);
    assert_eq!(sent.load(Ordering::SeqCst), 0, "no request went out");
    assert!(
        !h.items()
            .iter()
            .any(|i| matches!(i, TranscriptItem::User { .. })),
        "the brief is not stored, so it can be sent again on another door"
    );

    h.cfg.context_window = Some(head + DEFAULT_ROOM);
    h.submit_operator("the brief")
        .expect("a window that holds both is a start");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

/// A bridge's package has a parent seat and no parent session.
#[test]
fn a_package_is_refused_like_a_child() {
    let (mut h, sent, _bx) = opened("hb-seat", "", |c| c.parent_seat = Some("cc@x".into()));
    h.cfg.context_window = Some(h.head_tokens() + 10_000);
    h.submit_operator("the brief")
        .expect_err("a package's window has to hold the budget too");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
}

#[test]
fn the_operators_own_session_runs_in_what_room_there_is() {
    let (mut h, sent, _bx) = opened("hb-root", "", |_| {});
    h.cfg.context_window = Some(h.head_tokens() + 10_000);
    h.submit_operator("hello").expect("not a child's start");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

/// Only a START is refused: a child that has worked goes on, and the wall is its business.
#[test]
fn a_child_that_has_answered_is_not_refused_later() {
    let (mut h, sent, _bx) = opened("hb-later", "", child);
    h.cfg.context_window = Some(1_000_000);
    h.submit_operator("the brief").expect("a wide window");
    h.cfg.context_window = Some(h.head_tokens() + DEFAULT_ROOM - 1);
    h.submit_operator("more").expect("not a start");
    assert_eq!(sent.load(Ordering::SeqCst), 2);
}

#[test]
fn a_switch_onto_a_window_the_head_fills_is_refused_and_changes_nothing() {
    let doors = [
        door("wide", 1_048_576),
        door("small", 32_768),
        door("wider", 4_194_304),
    ];
    let (mut h, _, _bx) = opened("hb-switch", &doors.concat(), |_| {});
    h.set_provider(Some(on("wide"))).expect("the wide door");
    let head = h.head_tokens();
    let said = h
        .set_provider(Some(on("small")))
        .expect_err("32768 does not hold the head and 16384 more")
        .to_string();
    names_both(&said, head, 32_768);
    assert!(said.contains("small/small-model"), "names the door: {said}");
    assert_eq!(h.model_name(), "wide/wide-model");
    assert_eq!(h.config().context_window, Some(1_048_576));
    assert!(
        !h.move_fold_failed,
        "no fold was tried: a fold does not shrink the head"
    );
    h.set_provider(Some(on("wider")))
        .expect("a wider door is taken");
}

/// The `[fallback]` list passes over a door the head fills and says why.
#[test]
fn a_fallback_skips_a_door_the_head_fills() {
    let doors = [door("wide", 1_048_576), door("small", 32_768)];
    let (mut h, _, _bx) = opened("hb-fallback", &doors.concat(), |_| {});
    h.set_provider(Some(on("wide"))).expect("the wide door");
    h.cfg.fallback = vec!["small/small-model".into()];
    let e = letibot_turn::HttpError::Status {
        code: 429,
        body: r#"{"error":{"message":"Too Many Requests"}}"#.into(),
        retry_after: None,
    };
    assert_eq!(h.fall_back_from(&e, &mut Vec::new()), None);
    let skipped = h.hub.retained().iter().any(|e| {
        matches!(&e.event, letibot_sessionlog::event::SessionEvent::Warning { code, detail, .. }
            if code == "model_fallback_skip" && detail.contains("32768"))
    });
    assert!(skipped, "the skip names the window");
    assert_eq!(h.model_name(), "wide/wide-model");
}

/// A restart puts a session back on its own door, however small that door is.
#[test]
fn a_reopened_session_returns_to_its_small_door() {
    let (mut h, _, _bx) = opened("hb-return", &door("small", 32_768), |_| {});
    h.set_provider(Some(on("small")))
        .expect_err("as a choice it is refused");
    h.return_to_door(Some(on("small")))
        .expect("as a return it is not");
    assert_eq!(h.model_name(), "small/small-model");
}

/// A model lent for one turn is handed back even to a door too small to be chosen today.
#[test]
fn a_lent_model_is_handed_back_to_a_small_door() {
    let doors = [door("home", 1_048_576), door("lent", 4_194_304)];
    let (mut h, _, bx) = opened("hb-back", &doors.concat(), |_| {});
    h.set_provider(Some(on("home"))).expect("the home door");
    let back = h
        .turn_model("lent/lent-model")
        .expect("the lent door is taken")
        .expect("a move was made");
    let window = h.head_tokens() + DEFAULT_ROOM - 1;
    std::fs::write(
        bx.providers(),
        [door("home", window), door("lent", 4_194_304)].concat(),
    )
    .unwrap();
    h.set_provider(Some(on("home")))
        .expect_err("as a choice it is refused");
    h.end_turn_model(back).expect("as a return it is not");
    assert_eq!(h.model_name(), "home/home-model");
}

/// Back to the daemon's own server is a switch too.
#[test]
fn the_daemons_own_small_server_is_refused_the_same_way() {
    let (mut h, _, _bx) = opened("hb-own", &door("wide", 1_048_576), |c| {
        c.context_window = Some(32_768);
    });
    h.set_provider(Some(on("wide"))).expect("the wide door");
    let said = h
        .window_refuses_the_head("local", h.local_window.flatten())
        .expect("the server's own window is too small");
    names_both(&said, h.head_tokens(), 32_768);
}

/// `[sessions] min_work_tokens` is the budget, and 0 asks only that the head fits.
#[test]
fn the_budget_is_the_files_to_set() {
    let (mut h, sent, bx) = opened("hb-config", "", child);
    let file = bx.workspace().join("leticode.toml");
    let with = |n: u64| {
        std::fs::write(&file, format!("[sessions]\nmin_work_tokens = {n}\n")).unwrap();
        crate::leticode_config::LeticodeConfig::load(&file).expect("the key is known")
    };
    h.cfg.context_window = Some(h.head_tokens() + 4_000);
    h.cfg.leticode = with(4_001);
    assert!(h.submit_operator("the brief").is_err());
    h.cfg.leticode = with(4_000);
    h.submit_operator("the brief").expect("4000 is there");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}
