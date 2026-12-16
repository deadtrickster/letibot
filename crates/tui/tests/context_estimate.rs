//! The head's context meter marks an estimate with `~`, and a measured turn's own prompt count
//! replaces it without the mark.

use letibot_sessionlog::event::{FinishReason, Timings, Usage};
use letibot_sessionlog::protocol::{
    CONTEXT_ESTIMATED_KEY, CONTEXT_MARK_KEY, CONTEXT_WINDOW_KEY, Caps, PROTOCOL_VERSION,
    ServerFrame, SettingRow,
};
use letibot_sessionlog::registry::{SessionBrief, SessionWiring};
use letibot_sessionlog::{Hub, SessionEvent};
use letibot_tui::app::App;
use letibot_tui::ui::render::RenderConfig;

fn brief(tokens: u64) -> SessionBrief {
    SessionBrief {
        session_id: "s-est".into(),
        title: "e".into(),
        created_ms: 0,
        live: true,
        stored_items: 0,
        status: letibot_sessionlog::SessionStatus {
            session_id: "s-est".into(),
            seq: 1,
            items: 1,
            heads: 1,
            running: false,
            model: "m".into(),
            held_rooms: 0,
            last_ms: 0,
        },
        wiring: SessionWiring {
            model: "m".into(),
            dialect: "qwen3.8".into(),
            endpoint: "127.0.0.1:8082".into(),
            workspace: "/".into(),
        },
        parent_session_id: None,
        context_tokens: Some(tokens),
        context_cached: None,
        stored_end: None,
        nags_paused: None,
        waits_on_operator: 0,
        pending: Vec::new(),
        slug: String::new(),
        origin: letibot_sessionlog::SessionOrigin::Operator,
        moved_ms: 0,
        role: String::new(),
        shadow: None,
        forked_from: None,
    }
}

fn row(key: &str, value: &str) -> SettingRow {
    SettingRow {
        key: key.into(),
        value: value.into(),
        source: String::new(),
        editable: String::new(),
        choices: Vec::new(),
        tools: Vec::new(),
    }
}

fn hello(tokens: u64) -> (ServerFrame, std::sync::Arc<Hub>) {
    let hub = Hub::new("s-est");
    let att = hub.attach("tui", "test", Caps::default(), 0);
    let frame = ServerFrame::Hello {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s-est".into(),
        head_id: att.head_id,
        dropped: 0,
        snapshot: Some(Box::new(att.snapshot.expect("a snapshot"))),
        resumed_from: None,
        scrubbed: Default::default(),
        wiring: SessionWiring {
            model: "m".into(),
            dialect: "qwen3.8".into(),
            endpoint: "127.0.0.1:8082".into(),
            workspace: "/".into(),
        },
        sessions: vec![brief(tokens)],
    };
    (frame, hub)
}

fn screen(a: &mut App) -> String {
    a.screen(320, 30).join("\n")
}

#[test]
fn the_context_meter_marks_an_estimate_and_a_measured_turn_replaces_it() {
    let mut a = App::new(RenderConfig {
        width: 320,
        color: false,
        ..RenderConfig::default()
    });
    let (h, hub) = hello(28_549);
    a.apply(h);
    a.apply(ServerFrame::Settings {
        rows: vec![
            row(CONTEXT_WINDOW_KEY, "262144"),
            row(CONTEXT_MARK_KEY, "229376"),
            row(CONTEXT_ESTIMATED_KEY, "yes"),
        ],
    });
    let estimated = screen(&mut a);
    assert!(
        estimated.contains("~28.5k/262.1k ctx"),
        "the estimate is marked with ~: {estimated}"
    );

    a.apply(ServerFrame::Event(hub.publish(
        SessionEvent::TurnFinished {
            turn_id: "t1".into(),
            finish_reason: FinishReason::Eos,
            ends_turn: true,
            usage: Usage {
                prompt_tokens: 28_549,
                cached_tokens: 0,
                predicted_tokens: 1,
                cost_micros_usd: None,
                ..Default::default()
            },
            timings: Timings::default(),
            prefix_check: None,
            dialect_template_sha: String::new(),
        },
    )));
    let measured = screen(&mut a);
    assert!(
        measured.contains("28.5k/262.1k ctx") && !measured.contains("~28.5k/262.1k ctx"),
        "a measured round replaces the estimate: {measured}"
    );
}
