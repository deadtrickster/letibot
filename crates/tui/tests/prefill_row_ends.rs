//! The round's prefill row comes down at the round's first streamed byte, not at its end.
//!
//! A server's last prompt-progress frame can stop short of its own total: the operator's screen on
//! lab1x1 read `prefill 97% … ~5.6s left` under reasoning that had been streaming for minutes, for
//! the whole round, because nothing but an ending took the bar down (R523, mac1 #4548).

use letibot_sessionlog::event::{Envelope, PromptProgress, SessionEvent};
use letibot_sessionlog::protocol::{PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::{Hub, testing};
use letibot_tui::app::App;
use letibot_tui::ui::render::RenderConfig;

const W: usize = 100;
const H: usize = 24;

fn env(seq: u64, ts: u64, event: SessionEvent) -> Envelope {
    Envelope {
        session_id: "s".into(),
        seq,
        ts,
        event,
    }
}

/// A server's own last frame, at the operator's numbers: 97% of the prompt resident, 982 tok/s,
/// 5.6 s left - and no 100% frame behind it.
fn prefill(turn_id: &str) -> SessionEvent {
    SessionEvent::PromptProgress {
        turn_id: turn_id.into(),
        progress: PromptProgress {
            total: 183_300,
            cache: 100_000,
            processed: 177_800,
            time_ms: 79_226,
            estimated: false,
        },
    }
}

fn head() -> App {
    let mut app = App::new(RenderConfig {
        width: W,
        color: false,
        ..RenderConfig::default()
    });
    let hub = Hub::new("s");
    app.apply(ServerFrame::Hello {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s".into(),
        head_id: "h1".into(),
        dropped: 0,
        snapshot: Some(Box::new(hub.snapshot())),
        resumed_from: None,
        scrubbed: Default::default(),
        wiring: Default::default(),
        sessions: Vec::new(),
    });
    app.clock(1_000);
    app
}

/// The status row: the line directly above the composer's top edge.
fn status_row(screen: &[String]) -> usize {
    let top = screen
        .iter()
        .position(|l| l.contains('╭'))
        .unwrap_or_else(|| panic!("no composer box on this frame: {screen:#?}"));
    top - 1
}

#[test]
fn the_prefill_row_ends_at_the_rounds_first_streamed_byte() {
    let mut app = head();
    app.apply(ServerFrame::Event(env(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    app.apply(ServerFrame::Event(env(2, 1_100, prefill("t1"))));
    app.clock(228_000);
    let prefilling = app.screen(W, H);
    let at = status_row(&prefilling);
    assert!(
        prefilling[at].contains("prefill 97%"),
        "the premise: the server's last frame stopped at 97%: {:?}",
        prefilling[at]
    );
    assert!(
        prefilling[at].contains("~5.6s left"),
        "and its estimate is the one the operator saw: {:?}",
        prefilling[at]
    );

    // The reasoning streams, and no 100% frame ever comes behind it - the shape of the screenshot.
    app.clock(229_000);
    app.apply(ServerFrame::Event(env(
        3,
        229_000,
        testing::reasoning("t1", "checking the cache key"),
    )));
    let streaming = app.screen(W, H);
    assert!(
        !streaming[at].contains("prefill"),
        "the round's prefill row outlived the round's first byte: {:?}",
        streaming[at]
    );
    assert!(
        !streaming[at].contains("left"),
        "and its estimate with it: {:?}",
        streaming[at]
    );
    assert!(
        streaming[at].contains("Responding"),
        "the row is the turn's own words again: {:?}",
        streaming[at]
    );

    // A later delta of the same round does not put the bar back.
    app.clock(230_000);
    app.apply(ServerFrame::Event(env(
        4,
        230_000,
        testing::reasoning("t1", " and the prompt's head"),
    )));
    let later = app.screen(W, H);
    assert!(
        !later[at].contains("prefill"),
        "a second delta brought the bar back: {:?}",
        later[at]
    );
}

/// The next round has a prefill of its own, and its bar is drawn: the fix is about a round's
/// first byte, not about prefill rows being abolished.
#[test]
fn the_next_rounds_prefill_row_still_shows() {
    let mut app = head();
    app.apply(ServerFrame::Event(env(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    app.apply(ServerFrame::Event(env(2, 1_100, prefill("t1"))));
    app.apply(ServerFrame::Event(env(
        3,
        2_000,
        testing::delta("t1", "here"),
    )));
    // The round ends with the prompt still running: a tool call is next, and the daemon said so.
    app.apply(ServerFrame::Event(env(
        4,
        3_000,
        testing::turn_finished_round("t1"),
    )));
    let finished = app.screen(W, H);
    let at = status_row(&finished);
    assert!(
        !finished[at].contains("prefill"),
        "the first round's bar is still up: {:?}",
        finished[at]
    );

    app.apply(ServerFrame::Event(env(
        5,
        4_000,
        testing::turn_started("t2"),
    )));
    app.apply(ServerFrame::Event(env(6, 4_100, prefill("t2"))));
    app.clock(7_000);
    let second = app.screen(W, H);
    let at = status_row(&second);
    assert!(
        second[at].contains("prefill 97%"),
        "a later round's prefill row is the row it was: {:?}",
        second[at]
    );
}
