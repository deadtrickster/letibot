//! The one blank row between the conversation and the status row is a fixed part of the frame.
//! A call in flight draws its row in the conversation, above that blank, exactly where the row it
//! becomes is drawn when it finishes - so nothing on the screen moves at the settle.

use letibot_sessionlog::event::{Envelope, SessionEvent};
use letibot_sessionlog::protocol::{PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::{Hub, testing};
use letibot_transcript::TranscriptItem;
use letibot_tui::app::App;
use letibot_tui::ui::render::RenderConfig;

fn env(seq: u64, event: SessionEvent) -> Envelope {
    Envelope {
        session_id: "s".into(),
        seq,
        ts: 0,
        event,
    }
}

/// A head on a conversation taller than its window, so the body is full to its last row and any
/// movement in the transcript shows at the foot.
fn head() -> App {
    let mut app = App::new(RenderConfig {
        width: 100,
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
    for i in 0..20u64 {
        app.apply(ServerFrame::Event(env(
            i * 2 + 1,
            testing::appended(&format!("s.{i}"), "assistant"),
        )));
        app.apply(ServerFrame::Event(env(
            i * 2 + 2,
            testing::content(&format!("s.{i}"), &format!("row {i} says a thing")),
        )));
    }
    app
}

fn start(app: &mut App) {
    app.apply(ServerFrame::Event(env(100, testing::turn_started("t1"))));
    app.apply(ServerFrame::Event(env(
        101,
        testing::proposed_on("t1", "c1", "bash", "\"cargo test\""),
    )));
    app.apply(ServerFrame::Event(env(
        102,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
}

fn finish(app: &mut App) {
    app.apply(ServerFrame::Event(env(
        110,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "d".into(),
            inline_bytes: 1,
            full_bytes: 1,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        },
    )));
    app.apply(ServerFrame::Event(env(
        111,
        testing::appended("s.r", "tool_result"),
    )));
    app.apply(ServerFrame::Event(env(
        112,
        SessionEvent::TranscriptContent {
            item_id: "s.r".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "RESULT-of-the-call".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
}

/// The status row is the one directly above the composer's top edge, whichever state it is in.
fn status_row(screen: &[String]) -> usize {
    let top = screen
        .iter()
        .position(|l| l.contains('╭'))
        .unwrap_or_else(|| panic!("no composer box on this frame: {screen:#?}"));
    top - 1
}

/// The last row of the conversation: the lowest row above the spacer whose text is not blank.
fn last_line(screen: &[String], status: usize) -> usize {
    (0..status - 1)
        .rev()
        .find(|&r| !screen[r].trim().is_empty())
        .unwrap_or_else(|| panic!("no conversation on this frame: {screen:#?}"))
}

#[test]
fn the_spacer_stays_blank_and_a_running_call_never_lands_in_it() {
    let mut app = head();
    start(&mut app);
    let running = app.screen(100, 30);
    let status = status_row(&running);
    let in_flight = last_line(&running, status);
    assert!(
        running[status - 1].trim().is_empty(),
        "the spacer above the status row is {:?}: {running:#?}",
        running[status - 1]
    );
    assert!(
        running[in_flight].contains("Running"),
        "the running call's row is not in the conversation, on row {in_flight}: {running:#?}"
    );

    finish(&mut app);
    let settled = app.screen(100, 30);
    let settled_status = status_row(&settled);
    let done = last_line(&settled, settled_status);
    assert!(
        settled[settled_status - 1].trim().is_empty(),
        "the spacer above the status row is {:?}: {settled:#?}",
        settled[settled_status - 1]
    );
    assert!(
        settled[done].contains("RESULT-of-the-call"),
        "the settled row is not the conversation's last, on row {done}: {settled:#?}"
    );
    assert_eq!(
        (in_flight, status),
        (done, settled_status),
        "the conversation moved when the call ended: {settled:#?}"
    );
    // And nothing above the call moved either: the two frames are the same screen but for the row
    // the call draws in and the status row's own words.
    assert_eq!(
        running[..in_flight],
        settled[..done],
        "the rows above the call moved when it ended: {running:#?}\n---\n{settled:#?}"
    );
}
