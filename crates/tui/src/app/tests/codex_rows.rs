//! A Codex session as its daemon serves it: a few lines of prose and tool results of up to a
//! megabyte each, which the operator's verbosity hides. The rows weigh more than the daemon's view
//! and the head's window hold, and they draw less than one screen.

use super::*;
use letibot_sessionlog::view::{SessionView, SnapshotItem, ViewBounds};

const ROWS: usize = 118;

/// The tool results as `(ordinal, kilobytes)`; the row above each is the call it answers.
const RESULTS: &[(usize, usize)] = &[
    (8, 1),
    (13, 1),
    (15, 2),
    (17, 1),
    (20, 15),
    (22, 1),
    (27, 1),
    (29, 1),
    (34, 2),
    (36, 1),
    (38, 5),
    (40, 33),
    (42, 1004),
    (44, 90),
    (46, 1048),
    (48, 897),
    (50, 689),
    (52, 728),
    (54, 695),
    (56, 129),
    (58, 289),
    (60, 197),
    (62, 47),
    (64, 2),
    (67, 847),
    (69, 1048),
    (71, 229),
    (73, 374),
    (75, 572),
    (77, 2),
    (79, 238),
    (81, 137),
    (83, 202),
    (85, 681),
    (87, 17),
    (89, 28),
    (91, 17),
    (93, 28),
    (95, 44),
    (97, 51),
    (99, 31),
    (101, 1),
    (103, 77),
    (105, 79),
    (107, 1),
    (109, 1),
    (111, 1),
    (114, 1),
    (116, 1),
];

const PROMPTS: &[usize] = &[0, 1, 3, 5, 10, 24, 31];

/// The first row of the session's last turn.
const LAST_TURN: usize = 32;

fn row(i: usize) -> TranscriptItem {
    if let Some((_, kb)) = RESULTS.iter().find(|(at, _)| *at == i) {
        return TranscriptItem::ToolResult {
            call_id: format!("c{i}"),
            name: "shell".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "iVBORw0KGgoAAAAN".repeat(kb * 1000 / 16),
            edits: vec![],
            origin: None,
            media: None,
            blobs: vec![],
            ran_ms: None,
            decision: None,
        };
    }
    if PROMPTS.contains(&i) {
        return TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text {
                text: format!("prompt {i} asks"),
            }],
        };
    }
    let calls = RESULTS.iter().any(|(at, _)| *at == i + 1);
    TranscriptItem::Assistant {
        text: if calls {
            String::new()
        } else {
            format!("reply {i} says")
        },
        tool_calls: if calls {
            vec![letibot_transcript::ToolCall {
                id: format!("c{}", i + 1),
                name: "shell".into(),
                arguments: "{\"command\":\"base64 shot.png\"}".into(),
            }]
        } else {
            vec![]
        },
        truncated: false,
    }
}

/// The log's clock at row 0; each row is a millisecond after the one before it.
const TS: u64 = 1_000;

fn kind(item: &TranscriptItem) -> &'static str {
    match item {
        TranscriptItem::User { .. } => "user",
        TranscriptItem::ToolResult { .. } => "tool_result",
        _ => "assistant",
    }
}

fn stored(i: usize) -> SnapshotItem {
    let item = row(i);
    SnapshotItem {
        citations: Vec::new(),
        item_id: format!("s#t0.{i}"),
        kind: kind(&item).into(),
        ledger_head: String::new(),
        ts: TS + i as u64,
        item: Some(item),
    }
}

/// The session folded by the daemon's own view, under the bounds a daemon runs with.
fn the_daemons_view() -> SessionView {
    let mut view = SessionView::new("s", ViewBounds::default());
    let mut seq = 0u64;
    for i in 0..ROWS {
        let mut say = |view: &mut SessionView, event: SessionEvent| {
            seq += 1;
            view.apply(&env_at(seq, TS + i as u64, event));
        };
        if i == LAST_TURN {
            say(&mut view, testing::turn_started("t"));
        }
        let item = row(i);
        if i >= LAST_TURN {
            match &item {
                TranscriptItem::Assistant {
                    text, tool_calls, ..
                } => {
                    if !text.is_empty() {
                        say(&mut view, testing::delta("t", text));
                    }
                    for c in tool_calls {
                        say(&mut view, testing::proposed("t", &c.id, &c.name));
                    }
                }
                TranscriptItem::ToolResult { call_id, .. } => say(
                    &mut view,
                    SessionEvent::ToolFinished {
                        turn_id: "t".into(),
                        call_id: call_id.clone(),
                        outcome: letibot_transcript::ToolOutcome::Ok,
                        payload_digest: String::new(),
                        inline_bytes: 0,
                        full_bytes: 0,
                        spill: None,
                        repairs: 0,
                        edits: Vec::new(),
                    },
                ),
                _ => {}
            }
        }
        say(
            &mut view,
            SessionEvent::TranscriptAppended {
                item_id: format!("s#t0.{i}"),
                kind: kind(&item).into(),
                ledger_head: String::new(),
                body_bytes: 0,
                item: Some(Box::new(item)),
            },
        );
    }
    for event in [testing::turn_finished("t"), testing::turn_ended("t")] {
        seq += 1;
        view.apply(&env_at(seq, TS + ROWS as u64, event));
    }
    view
}

/// Answer every page the head has asked for the way the daemon does: the rows asked for, cut to
/// the newest ones inside its byte bound.
fn serve(a: &mut App) -> bool {
    let asked: Vec<(usize, usize)> = a
        .queued
        .iter()
        .filter_map(|x| match x {
            Action::FetchRows { from, count, .. } => Some((*from, *count)),
            _ => None,
        })
        .collect();
    a.queued.clear();
    for (from, count) in &asked {
        let mut rows: Vec<SnapshotItem> = (*from..(from + count).min(ROWS)).map(stored).collect();
        let (mut bytes, mut keep) = (0, 0);
        for it in rows.iter().rev() {
            let b = it.item.as_ref().map_or(0, |i| i.bytes());
            if keep > 0 && bytes + b > letibot_sessionlog::server::MAX_FETCH_BYTES {
                break;
            }
            bytes += b;
            keep += 1;
        }
        let cut = rows.len() - keep;
        rows.drain(..cut);
        a.apply(ServerFrame::RowsFetched {
            session_id: "s".into(),
            transcript: None,
            from: from + cut,
            rows,
        });
    }
    !asked.is_empty()
}

/// Draw, and go on drawing while the head has pages in flight. Bounded, so a head that fetches
/// and drops the same page for ever fails the test instead of hanging it.
fn settle(a: &mut App) -> String {
    let mut screen = a.screen(94, 48).join("\n");
    for _ in 0..60 {
        if !serve(a) {
            return screen;
        }
        screen = a.screen(94, 48).join("\n");
    }
    panic!("the head is still asking for pages after 60 answers:\n{screen}");
}

fn attached() -> App {
    attached_to(the_daemons_view())
}

fn attached_to(view: SessionView) -> App {
    let snap = view.snapshot(1_000, 0);
    assert!(
        snap.items_dropped > 0,
        "the premise: the rows weigh more than the daemon's view holds"
    );
    let mut a = app();
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(hello("s", vec![brief("s", "one", false)], snap));
    a.queued.clear();
    a
}

/// Seen 2027-01-02: a Codex session drew its last few rows on an empty pane, and no key or wheel
/// reached anything older, in that head or in one started afresh.
#[test]
fn a_codex_session_of_heavy_hidden_rows_scrolls_back_to_its_first_prompt() {
    let mut a = attached();
    let first = settle(&mut a);
    assert!(
        first.contains("reply 117 says"),
        "the newest row is not on the first frame:\n{first}"
    );
    let mut last = first;
    for _ in 0..40 {
        if last.contains("prompt 0 asks") {
            break;
        }
        a.key(Key::PageUp);
        last = settle(&mut a);
    }
    assert!(
        last.contains("prompt 0 asks"),
        "the first prompt cannot be reached by scrolling (base {}, {} rows held):\n{last}",
        a.items_base,
        a.items.len()
    );

    for _ in 0..40 {
        if a.following() {
            break;
        }
        a.key(Key::PageDown);
        last = settle(&mut a);
    }
    assert!(
        a.following() && last.contains("reply 117 says"),
        "the way back down does not reach the newest row:\n{last}"
    );
}

/// Every page lands above the one before it. The second page used to land under the first, so a
/// reader two pages up read the session out of order.
#[test]
fn the_pages_above_a_window_join_it_in_the_sessions_order() {
    let mut a = attached();
    let _ = settle(&mut a);
    for _ in 0..40 {
        if a.items_base == 0 {
            break;
        }
        a.key(Key::PageUp);
        let _ = settle(&mut a);
    }
    assert_eq!(a.items_base, 0, "the first row was not reached");
    assert_eq!(a.items_lead, 0, "the base's own rows were counted above it");
    let held: Vec<&str> = a.items.iter().map(|it| it.item_id.as_str()).collect();
    let session: Vec<String> = (0..ROWS).map(|i| format!("s#t0.{i}")).collect();
    assert_eq!(held, session, "the rows are not in the session's order");
}

/// What a head shows when it has room is the conversation, not blank rows under a stub of it.
#[test]
fn a_window_that_draws_less_than_a_screen_is_filled_from_the_rows_above_it() {
    let mut a = attached();
    let screen = settle(&mut a);
    assert!(
        screen.contains("prompt 31 asks"),
        "the pane has room and the rows above the window were not asked for:\n{screen}"
    );
}

/// Seen 2027-01-02 on the same screen: the last turn's prose stood under its rows a second time,
/// run together, because its first rows were above the window.
#[test]
fn a_finished_turn_that_began_above_the_window_is_drawn_once() {
    let mut a = attached();
    // No page is answered: this is the frame the snapshot alone draws.
    let screen = a.screen(94, 48).join("\n");
    assert_eq!(
        screen.matches("reply 117 says").count(),
        1,
        "the turn's words are drawn beside the rows that hold them:\n{screen}"
    );
}

/// A row no letibot tool could have written costs the head what the largest of them may.
#[test]
fn a_payload_past_the_stored_cap_is_held_cut_to_it() {
    let a = attached();
    let cap = letibot_transcript::stored::cap_for("shell");
    for it in &a.items {
        if let Some(TranscriptItem::ToolResult { payload, .. }) = &it.item {
            assert!(
                payload.len() <= cap,
                "{} holds {} bytes over the {cap} a stored row may",
                it.item_id,
                payload.len()
            );
        }
    }
}

const NOTICE: &str = "compacted here - Codex goes on from its own summary";

fn compacted(seq: u64, ts: u64) -> letibot_sessionlog::event::Envelope {
    env_at(
        seq,
        ts,
        SessionEvent::warning(
            "compacted:codex",
            format!("{NOTICE}; the rows above stay as history"),
        ),
    )
}

/// The notice is on the screen once, and `above` and `below` are on their own sides of it.
fn assert_marks(screen: &str, above: &str, below: &str) {
    assert_eq!(screen.matches(NOTICE).count(), 1, "one notice:\n{screen}");
    let at = |what: &str| {
        screen
            .find(what)
            .unwrap_or_else(|| panic!("{what:?} is not on the screen:\n{screen}"))
    };
    assert!(
        at(above) < at(NOTICE) && at(NOTICE) < at(below),
        "the notice is not between {above:?} and {below:?}:\n{screen}"
    );
}

/// Seen 2027-01-02: a Codex session compacted under an open head and the conversation said nothing.
#[test]
fn a_codex_compaction_is_marked_where_it_happened_and_keeps_its_place() {
    let mut a = attached();
    let _ = settle(&mut a);
    let rows = a.items.len();
    a.apply(ServerFrame::Event(compacted(1_001, TS + ROWS as u64)));
    let screen = settle(&mut a);
    assert_eq!(screen.matches(NOTICE).count(), 1, "no notice:\n{screen}");
    assert_eq!(a.items.len(), rows, "a compaction moved the head's rows");

    a.apply(ServerFrame::Event(env_at(
        1_002,
        TS + ROWS as u64 + 1,
        SessionEvent::TranscriptAppended {
            item_id: format!("s#t0.{ROWS}"),
            kind: "assistant".into(),
            ledger_head: String::new(),
            body_bytes: 0,
            item: Some(Box::new(TranscriptItem::Assistant {
                text: "the next turn answers".into(),
                tool_calls: vec![],
                truncated: false,
            })),
        },
    )));
    assert_marks(&settle(&mut a), "reply 117 says", "the next turn answers");
    // The history is rendered again from the end, which is the other of the two walks.
    a.reanchor_at_tail(40);
    assert_marks(&settle(&mut a), "reply 117 says", "the next turn answers");
}

/// A head that attaches later draws the notice at its row, and one from above the window is drawn
/// when the reader pages up to it.
#[test]
fn a_codex_compaction_above_the_window_is_met_on_the_way_up() {
    let mut view = the_daemons_view();
    // After row 24, a prompt, and before row 25, a reply: both above the window.
    view.apply(&compacted(900, TS + 24));
    let mut a = attached_to(view);
    let mut screen = settle(&mut a);
    for _ in 0..40 {
        if screen.contains("prompt 24 asks") {
            break;
        }
        a.key(Key::PageUp);
        screen = settle(&mut a);
    }
    assert_marks(&screen, "prompt 24 asks", "reply 25 says");
}

/// A session short enough to draw from its first row places the notice by the same rule.
#[test]
fn a_codex_compaction_a_snapshot_carries_is_drawn_at_its_row() {
    let mut view = SessionView::new("s", ViewBounds::default());
    for i in 0..3u64 {
        view.apply(&env_at(
            i + 1,
            TS + i,
            SessionEvent::TranscriptAppended {
                item_id: format!("s#t0.{i}"),
                kind: "assistant".into(),
                ledger_head: String::new(),
                body_bytes: 0,
                item: Some(Box::new(TranscriptItem::Assistant {
                    text: format!("line {i} says"),
                    tool_calls: vec![],
                    truncated: false,
                })),
            },
        ));
    }
    view.apply(&compacted(4, TS + 1));
    let mut a = app();
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        view.snapshot(4, 0),
    ));
    assert_marks(&a.screen(94, 30).join("\n"), "line 1 says", "line 2 says");
}

/// A command's row as Codex reports one that printed a crop: the call, then an `ok` result whose
/// output is the PNG's base64 on one line.
fn a_printed_crop(a: &mut App, output: String) {
    for (seq, item) in [
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "exec-1".into(),
                name: "shell".into(),
                arguments: "{\"command\":\"/bin/bash -lc \\\"cd .review-shots; python3 -B - <<'PY'\\nfrom PIL import Image\\nPY\\\"\"}".into(),
            }],
            truncated: false,
        },
        TranscriptItem::ToolResult {
            call_id: "exec-1".into(),
            name: "shell".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: output,
            edits: vec![],
            origin: None,
            media: None,
            blobs: vec![],
            ran_ms: Some(45),
            decision: None,
        },
    ]
    .into_iter()
    .enumerate()
    {
        a.apply(ServerFrame::Event(env(
            seq as u64 + 1,
            SessionEvent::TranscriptAppended {
                item_id: format!("s#t0.{seq}"),
                kind: kind(&item).into(),
                ledger_head: String::new(),
                body_bytes: 0,
                item: Some(Box::new(item)),
            },
        )));
    }
}

fn a_crop() -> String {
    let png = letibot_transcript::testing::png(660, 155);
    format!("{}\n", letibot_transcript::media::encode_base64(&png))
}

fn an_open_head() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a
}

/// Seen 2027-01-02: `Ran "/bin/bash -lc ..." · ok · iVBORw0KGgoAAAANSUhEUgAAApQ...`. The picture a
/// command printed is drawn as any tool's picture is.
#[test]
fn a_picture_codex_printed_is_drawn_where_the_terminal_can() {
    let mut a = an_open_head();
    a.set_proto(rano::term::Proto::Kitty);
    a_printed_crop(&mut a, a_crop());
    for (w, h) in [(80, 24), (94, 48), (120, 36)] {
        let screen = a.screen(w, h).join("\n");
        assert!(
            screen.contains('\u{10EEEE}'),
            "no picture at {w}x{h}:\n{screen}"
        );
        assert!(!screen.contains("iVBOR"), "its base64 is drawn:\n{screen}");
    }
    assert!(
        !a.take_image_uploads().is_empty(),
        "the terminal was never sent the picture"
    );
}

/// Where the terminal draws no pictures the row says what it is, and the viewer's key reaches it.
#[test]
fn a_picture_codex_printed_is_named_where_the_terminal_cannot() {
    let mut a = an_open_head();
    a_printed_crop(&mut a, a_crop());
    let screen = a.screen(94, 48).join("\n");
    assert!(
        screen.contains("PNG 660×155 · 399 KB"),
        "the row does not name its picture:\n{screen}"
    );
    assert!(!screen.contains("iVBOR"), "its base64 is drawn:\n{screen}");
    assert!(
        a.newest_summary_picture().is_some(),
        "ctrl-v has no picture to open"
    );
}

/// Codex keeps the two ends of an output over a megabyte. Half a picture is not drawn, and its
/// text is not either, folded or open.
#[test]
fn a_picture_codex_cut_is_named_and_never_drawn_as_text() {
    let png = letibot_transcript::testing::png(1000, 400);
    let b64 = letibot_transcript::media::encode_base64(&png);
    let (head, rest) = b64.split_at(524_288);
    let (gone, tail) = rest.split_at(rest.len() - 524_287);
    let output = format!("{head}\n... {} bytes omitted ...\n{tail}", gone.len());
    let mut a = an_open_head();
    a.set_proto(rano::term::Proto::Kitty);
    a_printed_crop(&mut a, output);
    for open in [false, true] {
        if open {
            a.tools = Fold::Open;
            a.invalidate_history();
        }
        let screen = a.screen(120, 36).join("\n");
        assert!(
            screen.contains("PNG 1000×400 · 1.5 MB · cut in the output"),
            "the row does not name its picture (open: {open}):\n{screen}"
        );
        assert!(
            !screen.contains("iVBOR") && !screen.contains("AAAA/w"),
            "base64 is drawn (open: {open}):\n{screen}"
        );
    }
}
