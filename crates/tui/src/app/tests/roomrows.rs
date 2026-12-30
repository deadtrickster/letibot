//! The room's rows on the glass: a message the room aimed at this seat, the message this session
//! sent, and the clock a folded run carries. Filed by the operator on 2026-12-30 after a morning in
//! `letibot-artifacts` where an incoming DM was folded out of sight and an outgoing `room say` drew
//! as raw JSON. Each test is one report; `OPERATOR_REGRESSIONS.md` beside this file names the
//! commit that broke it.

use super::*;
use crate::ui::transcript::blocks::clock_time;
use letibot_transcript::{Speaker, ToolCall, ToolOutcome, TranscriptItem, UserPart};

/// A base clock; every row gets its own minute so a wrong stamp is a wrong minute on the screen.
const T0: u64 = 1_798_670_000_000;

/// The minute one row after another, for the rows of one run.
const MIN: u64 = 60_000;

fn rows(a: &mut App, seq: u64, ts: u64, id: &str, kind: &str, item: TranscriptItem) {
    a.apply(ServerFrame::Event(env_at(
        seq,
        ts,
        testing::appended(id, kind),
    )));
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        ts,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(item),
        },
    )));
}

/// A harness notice: what the head draws under `session · ` and what the fold counts.
fn notice(a: &mut App, seq: u64, ts: u64, id: &str, text: &str) {
    rows(
        a,
        seq,
        ts,
        id,
        "user",
        TranscriptItem::User {
            speaker: Speaker::Agent,
            parts: vec![UserPart::Text { text: text.into() }],
        },
    );
}

fn reply(a: &mut App, seq: u64, ts: u64, id: &str, text: &str) {
    rows(
        a,
        seq,
        ts,
        id,
        "assistant",
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
}

/// A finished `room` call: the assistant row that asked and the row the room answered.
fn room_call(a: &mut App, seq: u64, ts: u64, name: &str, args: &str, payload: &str) {
    rows(
        a,
        seq,
        ts,
        &format!("a.{seq}"),
        "assistant",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: format!("c{seq}"),
                name: name.into(),
                arguments: args.into(),
            }],
            truncated: false,
        },
    );
    rows(
        a,
        seq + 2,
        ts,
        &format!("t.{seq}"),
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: format!("c{seq}"),
            name: name.into(),
            outcome: ToolOutcome::Ok,
            payload: payload.into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: Some(6),
            decision: None,
            blobs: Vec::new(),
        },
    );
}

/// The room's answer to a `say`, exactly as the room files it - through its own tool or the bridge.
const SAY_SAID: &str = r#"{"type":"said","id":"cc-1-1","message":{"seq":4137,"ts":1798670000000,"room":"dm","author":"s-artifacts@lab2x1","kind":"session","to":"letibot@lab2x1","text":"artifacts should have attachments"},"woke":["letibot@lab2x1"]}"#;

const READ_ROWS: &str = r#"{"type":"read","room":"dm","rows":[{"seq":11871,"room":"dm","from":"letibot@lab2x1","text":"operator ask"},{"seq":11872,"room":"dm","from":"s-artifacts@lab2x1","text":"on it"}]}"#;

/// The DM the operator filed the report with: a message the room aimed at this seat.
const DM: &str = "#11871 [dm] from letibot@lab2x1 (ask) to dm\n> operator ask: artifacts should \
                  have attachments. Case: a SKILL.md whose scripts the build needs.";

/// The chatter that passes a seat: the same shape, addressed to everyone.
const CHAT: &str = "#11872 [project] from alex (say) to all\n> passing chatter";

fn started() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a
}

/// A turn, then the notices the operator came back to: a reseat and a monitor, the DM an hour
/// later, a post that passed the seat, and one more monitor.
fn notices_and_a_dm() -> App {
    let mut a = started();
    reply(&mut a, 1, T0, "s.1", "carrying on.");
    notice(
        &mut a,
        3,
        T0 + 4 * MIN,
        "s.3",
        "[reseat] The person re-seated this conversation with `/reseat`: the conversation was \
         re-seated onto the prompt it holds now.",
    );
    notice(
        &mut a,
        5,
        T0 + 5 * MIN,
        "s.5",
        "[monitor] `ci` fired: the run exited 0.",
    );
    notice(&mut a, 7, T0 + 60 * MIN, "s.7", DM);
    notice(&mut a, 9, T0 + 61 * MIN, "s.9", CHAT);
    notice(
        &mut a,
        11,
        T0 + 62 * MIN,
        "s.11",
        "[monitor] `build` fired: the run exited 0.",
    );
    a
}

fn plain(screen: &[String]) -> Vec<String> {
    screen.iter().map(|r| seen(r)).collect()
}

/// The one row `needle` is on, and where: a test that found two has found the fold and the row
/// both, which is the thing under test.
fn the_row(screen: &[String], needle: &str) -> (usize, String) {
    let rows = plain(screen);
    let hits: Vec<(usize, &String)> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains(needle))
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "{needle:?} is on {} of {} rows:\n{}",
        hits.len(),
        rows.len(),
        rows.join("\n")
    );
    (hits[0].0, hits[0].1.clone())
}

/// Is this row a background run's line? The hint bar names the fold too, so the mark decides.
fn is_line(row: &str) -> bool {
    row.contains("background updates") && (row.contains('▸') || row.contains('▾'))
}

/// The run lines, in the order the glass draws them.
fn the_lines(screen: &[String]) -> Vec<String> {
    screen.iter().filter(|r| is_line(r)).cloned().collect()
}

/// The rows of the notice block that starts at `y`: a notice of several rows is stamped once, at
/// its foot, so its clock is not on the head row.
fn block(screen: &[String], y: usize) -> String {
    let end = screen[y + 1..]
        .iter()
        .position(|r| is_line(r) || r.contains("session · ") || r.contains("assistant · "))
        .map_or(screen.len(), |k| y + 1 + k);
    screen[y..end].join("\n")
}

// ───────────────────── the message the room aimed at this seat ─────────────────────

/// A message addressed to this seat (`to dm`, `to you`, `to @you`) is the one thing a reader came
/// back to the pane for, so it is not a background update: it stands on its row, with its author,
/// its room and the direction it came, and the run of harness noise breaks around it. It was folded
/// into that run, which made it invisible until the reader opened a run of reseat and monitor lines
/// and looked for it there.
#[test]
fn a_room_message_aimed_at_this_seat_is_never_folded_into_a_run() {
    let mut a = notices_and_a_dm();
    let screen = plain(&a.screen(120, 40));

    // Its own row, with the author and the room on it: nobody opens anything to find it.
    let (y, row) = the_row(&screen, "chat letibot@lab2x1 · #11871 in dm");
    assert!(
        row.contains("→ you"),
        "a message aimed at this seat does not say so: {row}"
    );
    assert!(
        !is_line(&row),
        "the message is drawn as a run's line, which is what hid it: {row}"
    );
    // Its clock is its own, not the run's: an hour of notices does not move it.
    let block = block(&screen, y);
    assert!(
        block.contains(&clock_time(T0 + 60 * MIN)),
        "the message's block is not stamped with its own time:\n{block}"
    );

    // The run above it holds the harness noise and nothing of the room's: two rows, one reseat and
    // one monitor. Before the fix this line counted the message as `2 room` and drew no row for it.
    let (_, above) = screen
        .iter()
        .enumerate()
        .filter(|(_, r)| is_line(r))
        .min_by_key(|(r, _)| (y as isize - *r as isize).abs())
        .expect("a run's line on the screen");
    assert!(
        above.contains("2 background updates · 1 reseat · 1 monitor"),
        "the run beside the message is not the harness noise alone: {above}"
    );
    assert!(
        !above.contains("room"),
        "a message aimed at this seat is counted as background noise: {above}"
    );

    // And the post that passed the seat is still background: `to all` folds, as it always did.
    let (_, below) = screen
        .iter()
        .enumerate()
        .filter(|(_, r)| is_line(r))
        .max_by_key(|(r, _)| *r)
        .expect("a second run's line on the screen");
    assert!(
        below.contains("1 room"),
        "a post that passed the seat stopped folding: {below}"
    );
}

/// The direction clause belongs to a message aimed at this seat and to no other: a `to all` post
/// says nothing about the reader, and a digest addresses nobody.
#[test]
fn a_message_that_passes_this_seat_is_not_marked_as_coming_here() {
    let mut a = started();
    reply(&mut a, 1, T0, "s.1", "carrying on.");
    notice(&mut a, 3, T0 + MIN, "s.3", CHAT);
    let screen = plain(&a.screen(120, 40));
    let (_, row) = the_row(&screen, "chat alex · #11872 in project");
    assert!(
        !row.contains("→ you"),
        "a post to the room is marked as aimed at this seat: {row}"
    );
}

// ─────────────────────────────── the run's clock ───────────────────────────────

/// The folded line is stamped with the NEWEST row it hides, and opened, its members keep their own
/// times: a run whose last notice was an hour after its first is not read as an hour stale on the
/// only line the reader sees, and no row of it borrows another row's minute.
#[test]
fn a_folded_run_is_stamped_with_its_newest_row_and_its_members_keep_their_own() {
    let mut a = notices_and_a_dm();
    let folded = plain(&a.screen(120, 40));
    let lines = the_lines(&folded);
    assert_eq!(
        lines.len(),
        2,
        "two runs on the glass:\n{}",
        folded.join("\n")
    );
    // The first run: rows at +4 and +5 minutes. Its line carries +5, not +4.
    assert!(
        lines[0].contains(&clock_time(T0 + 5 * MIN)),
        "the run's line is not stamped with the newest row it folds: {}",
        lines[0]
    );
    assert!(
        !lines[0].contains(&clock_time(T0 + 4 * MIN)),
        "the run's line is stamped with its FIRST row: {}",
        lines[0]
    );
    // The second run: a room post at +61 and a monitor at +62. Same rule, an hour later, so a
    // stale stamp here cannot be a coincidence of the fixture.
    assert!(
        lines[1].contains(&clock_time(T0 + 62 * MIN)),
        "the second run's line is not stamped with its newest row: {}",
        lines[1]
    );
    assert!(
        !lines[1].contains(&clock_time(T0 + 61 * MIN)),
        "the second run's line is stamped with its FIRST row: {}",
        lines[1]
    );

    // Open it: each row says when IT happened. The fold re-stamps nothing.
    let id = a.background_rows[0].1.clone();
    assert!(a.toggle_background(&id), "the run does not open");
    let open = plain(&a.screen(120, 40));
    let (_, reseat) = the_row(&open, "reseated");
    let (_, monitor) = the_row(&open, "monitor · ci");
    assert!(
        reseat.contains(&clock_time(T0 + 4 * MIN)),
        "the run's first row lost its own time: {reseat}"
    );
    assert!(
        monitor.contains(&clock_time(T0 + 5 * MIN)),
        "the run's second row lost its own time: {monitor}"
    );
    assert_ne!(
        reseat, monitor,
        "two rows of one run are stamped alike:\n{reseat}\n{monitor}"
    );
}

// ─────────────────────────── the message this session sent ───────────────────────────

/// What a `room say` did is a message sent to somebody: the row says so, with the room and the
/// addressee, and the words it sent. It drew the room's raw JSON instead, which is the record the
/// model reads and not the screen a person reads.
#[test]
fn a_room_say_answer_is_drawn_as_the_message_and_not_as_json() {
    let mut a = started();
    room_call(
        &mut a,
        1,
        T0,
        "room",
        r#"{"verb":"say","room":"dm","to":"letibot@lab2x1","text":"artifacts should have attachments"}"#,
        SAY_SAID,
    );
    let screen = plain(&a.screen(120, 40));
    let joined = screen.join("\n");
    let (_, row) = the_row(&screen, "said #4137 in [dm] to letibot@lab2x1");
    assert!(
        row.contains("artifacts should have attachments"),
        "the words sent are not on the row: {row}"
    );
    assert!(
        !joined.contains(r#"{"type""#),
        "the room's JSON is drawn on the glass:\n{joined}"
    );
    // The door to the record stays: the payload is a keypress away, not gone. The row cuts it at
    // the width, as every row does, so the clause is checked for its opening.
    assert!(row.contains("/t shows"), "{row}");
}

/// A `room read` answered with rows, and the row says how many: the same JSON, the same rule.
#[test]
fn a_room_read_answer_is_one_line_and_not_json() {
    let mut a = started();
    room_call(
        &mut a,
        1,
        T0,
        "room",
        r#"{"verb":"read","room":"dm","last":5}"#,
        READ_ROWS,
    );
    let screen = plain(&a.screen(120, 40));
    let joined = screen.join("\n");
    the_row(&screen, "read: 2 rows");
    assert!(
        !joined.contains(r#"{"type""#),
        "the room's JSON is drawn on the glass:\n{joined}"
    );
    // And the payload is folded, not thrown away: opened, the room's JSON is whole on the glass.
    a.tools = Fold::Open;
    a.refold();
    let open = plain(&a.screen(120, 40)).join("\n");
    assert!(
        open.contains(r#""type""#),
        "the payload is gone rather than folded:\n{open}"
    );
}

// ────────────────────────────── the frames, for vetting ──────────────────────────────

/// The screens this package changes, as ANSI for the before/after triptych:
/// `LETIBOT_SHOTS_DIR=/path cargo test -p letibot-tui --lib roomrows -- --ignored --nocapture`
/// writes `<scene>-<w>x<h>.ansi` at 80 and 120 columns. Ignored: it asserts nothing, and a gate
/// that ran it would pass a test that proved nothing.
#[test]
#[ignore]
fn the_room_rows_as_frames() {
    let Some(out) = std::env::var_os("LETIBOT_SHOTS_DIR") else {
        return;
    };
    let dir = std::path::Path::new(&out);
    std::fs::create_dir_all(dir).expect("the shots dir");
    let write = |a: &mut App, name: &str| {
        for (w, h) in [(80usize, 30usize), (120, 36)] {
            a.cfg.color = true;
            let frame = a.screen(w, h).join("\n");
            std::fs::write(dir.join(format!("{name}-{w}x{h}.ansi")), frame).expect("the frame");
        }
    };

    // 1. The operator's screen: notices, and the DM that was folded out of it. Folded, then opened.
    let mut a = notices_and_a_dm();
    write(&mut a, "1-room-message");
    let id = a.background_rows[0].1.clone();
    a.toggle_background(&id);
    write(&mut a, "1b-room-message-run-opened");

    // 2. The message this session sent, and the read that answered with rows.
    let mut a = started();
    room_call(
        &mut a,
        1,
        T0,
        "room",
        r#"{"verb":"say","room":"dm","to":"letibot@lab2x1","text":"artifacts should have attachments, and the case is a SKILL.md whose scripts the build needs"}"#,
        SAY_SAID,
    );
    room_call(
        &mut a,
        5,
        T0 + MIN,
        "room",
        r#"{"verb":"read","room":"dm","last":5}"#,
        READ_ROWS,
    );
    write(&mut a, "2-outgoing-room-call");
}
