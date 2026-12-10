//! The monitors pane: what this session is watching, counted on the composer's edge.

use super::*;
use letibot_sessionlog::activity::{Activity, Waiting};
use letibot_sessionlog::protocol::MonitorEntry;

fn attached() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a
}

fn table(monitors: Vec<MonitorEntry>) -> ServerFrame {
    ServerFrame::Jobs {
        seq: 0,
        session_id: "s".into(),
        jobs: Vec::new(),
        monitors,
    }
}

fn live(name: &str) -> MonitorEntry {
    MonitorEntry {
        name: name.into(),
        watching: "a timer of 60s".into(),
        owner: "session".into(),
        declared_by: "turn 4".into(),
        child: String::new(),
        repeat: true,
        live: true,
        ends_at_ms: letibot_sessionlog::registry::now_ms() + 600_000,
        fired: 2,
        ended: String::new(),
    }
}

fn ended(name: &str, how: &str) -> MonitorEntry {
    MonitorEntry {
        name: name.into(),
        watching: "job j4".into(),
        live: false,
        ended: how.into(),
        ..MonitorEntry::default()
    }
}

/// A monitor that is still waiting is on the screen - counted on the composer's edge, and a
/// click on the count opens its pane and asks for the table. Before this a monitor showed only
/// once it fired; an ended one is not counted.
#[test]
fn a_watching_monitor_is_counted_and_the_count_opens_its_pane() {
    let mut a = attached();
    a.apply(table(vec![
        live("tick"),
        ended("build", "FIRED after 3.0s — exited 0"),
    ]));
    let screen = a.screen(100, 24);
    let hits = a.box_top_hits.expect("the edge was drawn");
    let row = &screen[hits.row];
    assert!(row.contains("1 monitor watching"), "edge row: {row:?}");
    let (col, w) = hits.monitors.expect("its label is a target");
    assert_eq!(
        a.key(Key::Click {
            x: (col + w / 2) as u16,
            y: hits.row as u16,
        }),
        Some(Action::ListJobs),
        "opening the pane asks for the table it draws"
    );
    assert!(a.is_open(Surface::Monitors));
    assert!(!a.is_open(Surface::Jobs), "its own pane, not the jobs pane");
    let pane = a.screen(120, 30).join("\n");
    assert!(pane.contains("▸ [~] tick"), "{pane}");
    assert!(pane.contains("watching a timer of 60s"), "{pane}");
    assert!(pane.contains("repeats · fired 2×"), "{pane}");
    assert!(
        pane.contains("[x] build — FIRED after 3.0s — exited 0"),
        "{pane}"
    );
}

/// `/monitors` opens it, and `x` retires the one under the cursor through the daemon's verb,
/// so the record says the operator did it. With nothing live, `del` does nothing.
#[test]
fn del_retires_the_monitor_under_the_cursor() {
    let mut a = attached();
    a.apply(table(vec![live("tick"), live("port")]));
    a.command("monitors");
    assert!(a.is_open(Surface::Monitors));
    a.key(Key::Down);
    assert_eq!(
        a.key(Key::Delete),
        Some(Action::Slash {
            line: "monitor retire port".into()
        })
    );
    a.apply(table(vec![ended(
        "port",
        "retired by the operator after 9s",
    )]));
    assert_eq!(a.key(Key::Delete), None, "nothing live to retire");
    assert!(
        !a.box_top(100).0.contains("monitor"),
        "an ended monitor is not counted"
    );
}

/// Enter shows a monitor whole, with the call that armed it, so a timer says what it is for.
#[test]
fn enter_shows_the_monitor_and_the_call_that_armed_it() {
    let mut a = attached();
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("r.1", "assistant"),
    )));
    a.record_item(
        "r.1",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c1".into(),
                name: "monitor".into(),
                arguments: r#"{"name":"tick","timer_ms":60000,"repeat":true,"owner":"session"}"#
                    .into(),
            }],
            truncated: false,
        },
    );
    a.apply(table(vec![live("tick")]));
    a.command("monitors");
    a.key(Key::Enter);
    assert!(
        a.is_open(Surface::Listing),
        "the details opened over the pane"
    );
    let shown = a.screen(100, 40).join("\n");
    assert!(shown.contains("watching   a timer of 60s"), "{shown}");
    assert!(shown.contains("the call that armed it:"), "{shown}");
    assert!(shown.contains("\"timer_ms\": 60000"), "{shown}");
    a.key(Key::Esc);
    assert!(a.is_open(Surface::Monitors), "esc comes back to the pane");
}

/// A RUNNING child's watch is on the parent's pane, named to the child that armed it - the same
/// defect as the jobs pane (mac1 #4421): a parent shown an empty table while its child was waiting
/// on a port. The child's name rides the words a reader reads (`declared_by`); the row's own `name`
/// is untouched, because the parent may see the watch and may not retire it.
#[test]
fn a_childs_monitor_is_named_to_the_child_and_keeps_its_own_name() {
    let mut a = attached();
    a.apply(table(vec![MonitorEntry {
        child: "build · s-parent-sub-1".into(),
        ..live("api-up")
    }]));
    assert_eq!(
        a.monitors[0].child, "build · s-parent-sub-1",
        "the frame's own field is what the pane reads"
    );
    assert_eq!(
        a.monitors[0].name, "api-up",
        "the watch keeps its name - a parent must not be able to act on it as its own"
    );
    a.command("monitors");
    assert!(a.is_open(Surface::Monitors));
    let pane = a.screen(120, 30).join("\n");
    assert!(pane.contains("▸ [~] api-up"), "{pane}");
    assert!(
        pane.contains("declared by build · s-parent-sub-1 · turn 4"),
        "the row says whose watch it is, beside what it was declared by: {pane}"
    );
}

/// The daemon's activity says a monitor exists - declared, retired or fired - and no `Jobs`
/// frame has come: the head asks for the table itself, the way a job event does. Before this a
/// head that attached to a session with a live monitor drew `waiting on: monitor …` forever
/// with an empty box-top and an empty pane (mac1 #4423).
#[test]
fn a_monitor_in_the_wait_list_asks_for_the_table_and_the_box_top_counts_it() {
    let mut a = attached();
    // The attach's own asks are not this test's: drain them and let the (empty) table answer,
    // so the only `ListJobs` left to take is the one the activity event owes.
    a.take_actions();
    a.apply(table(Vec::new()));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Monitor("iteration13-written".into())]),
        },
    )));
    assert!(
        a.take_actions().contains(&Action::ListJobs),
        "the wait list moved and the table was never asked for"
    );
    a.apply(table(vec![live("iteration13-written")]));
    let screen = a.screen(100, 24);
    let hits = a.box_top_hits.expect("the edge was drawn");
    let row = &screen[hits.row];
    assert!(row.contains("1 monitor watching"), "edge row: {row:?}");
}

/// The `waiting on: monitor …` words are a door: a click on them opens the monitors view, the
/// same as the box-top count, and asks for the table on the way in.
#[test]
fn the_waiting_monitor_words_open_the_monitors_view() {
    let mut a = attached();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Monitor("iteration13-written".into())]),
        },
    )));
    let screen = a.screen(110, 30);
    assert!(
        screen
            .iter()
            .any(|l| l.contains("waiting on: monitor iteration13-written")),
        "the row is drawn: {screen:#?}"
    );
    let hit = a
        .hits
        .iter()
        .find(|h| h.target == Target::WaitingMonitor)
        .expect("the drawn wait words are a target");
    assert_eq!(
        a.key(Key::Click {
            x: (hit.rect.x + hit.rect.w / 2) as u16,
            y: hit.rect.y as u16,
        }),
        Some(Action::ListJobs),
        "the door asks for the table it draws"
    );
    assert!(a.is_open(Surface::Monitors));
}
