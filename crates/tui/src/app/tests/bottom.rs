//! The conversation's foot: between two frames a row moves only when content is appended.
//!
//! This is [`App::body_window`]'s stated invariant, and why each source below has a test here.
//! Two of them were drawn as rows of their own and had to move: a tool call being written (now a
//! segment of the status row) and the run marker (now the row the reply's air was on). Three are
//! pinned as they are: a live card, an edit's diff preview and a warning - each already enters once,
//! at a settle point, and the replay is what says so. The rest of the file is the instrument.
//!
//! The instrument is the replay: a recorded streaming turn, applied one event at a time with a
//! frame drawn after each, and three positions read off every frame - the body's height, every
//! landed row's first line, and the glass row of the conversation's last line. A frame whose
//! transcript was GIVEN nothing (no row landed, no text or thinking streamed in, no call became
//! final) must leave all three as they were.

use super::*;

const W: usize = 100;
const H: usize = 24;

/// What one frame left of the conversation. Three facts, all positions - a spinner's glyph and a
/// count's number change without moving anything, so nothing here reads the words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mark {
    /// Every line of the body, the live pane and the echo included.
    body: usize,
    /// Each landed row's first line and how many lines it drew.
    spans: Vec<(usize, usize, usize)>,
    /// The glass row the conversation's last line was drawn on.
    foot: Option<usize>,
}

/// What the transcript has been GIVEN: the only facts a frame may grow for. Rows that landed, the
/// answer and the thinking in flight, and the calls the turn has drawn with whether each ended.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Given {
    /// Every row the transcript holds, filled or announced.
    rows: Vec<String>,
    /// The rows whose body has arrived.
    filled: usize,
    prose: usize,
    thinking: usize,
    calls: Vec<(String, bool)>,
}

impl Given {
    /// The transcript was given more, so a frame may lay out differently.
    fn grew_from(&self, before: &Given) -> bool {
        self.rows.len() > before.rows.len()
            || self.filled > before.filled
            || self.prose > before.prose
            || self.thinking > before.thinking
            || self.calls.iter().any(|c| !before.calls.contains(c))
    }
}

fn given(a: &App) -> Given {
    Given {
        rows: a.items.iter().map(|i| i.item_id.clone()).collect(),
        filled: a.items.iter().filter(|i| i.item.is_some()).count(),
        prose: a.turn.as_ref().map_or(0, |t| t.text.raw().len()),
        thinking: a.turn.as_ref().map_or(0, |t| {
            if a.visibility.shows(Show::Thinking) {
                t.reasoning.raw().len()
            } else {
                0
            }
        }),
        calls: a
            .turn
            .as_ref()
            .map(|t| {
                t.calls
                    .iter()
                    .map(|c| {
                        (
                            c.call_id.clone(),
                            matches!(c.state, CallState::Finished { .. }),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn mark(a: &App, screen: &[String]) -> Mark {
    Mark {
        body: a.body_len,
        spans: a.spans.iter().map(|s| (s.row, s.at, s.lines)).collect(),
        foot: foot_row(screen),
    }
}

/// The glass row the conversation's last line was drawn on: the last row above the status row that
/// is not blank. The status row is the one directly above the composer's top edge - it is on the
/// same pane and is not part of the conversation.
fn foot_row(screen: &[String]) -> Option<usize> {
    let edge = screen
        .iter()
        .position(|r| r.trim_start().starts_with('╭'))
        .unwrap_or(screen.len());
    let above = screen.get(..edge.saturating_sub(1)).unwrap_or_default();
    above.iter().rposition(|r| !r.trim().is_empty())
}

/// One frame, with the facts the next one is checked against.
struct Frame {
    step: &'static str,
    given: Given,
    mark: Mark,
    screen: Vec<String>,
}

/// A recorded streaming turn: the events, in the order a daemon published them, and the step names
/// a failure is reported by.
struct Replay {
    app: App,
    frames: Vec<Frame>,
}

impl Replay {
    fn new(mut app: App) -> Replay {
        let screen = app.screen(W, H);
        let frames = vec![Frame {
            step: "attached",
            given: given(&app),
            mark: mark(&app, &screen),
            screen,
        }];
        Replay { app, frames }
    }

    fn apply(&mut self, step: &'static str, event: SessionEvent) {
        let seq = self.app.seq;
        self.app.apply(ServerFrame::Event(env(seq + 1, event)));
        let screen = self.app.screen(W, H);
        self.frames.push(Frame {
            step,
            given: given(&self.app),
            mark: mark(&self.app, &screen),
            screen,
        });
    }

    /// Every frame pair, checked: a frame the transcript was given nothing for must be the frame
    /// before it, in every position. The first pair that is not is reported with both screens.
    fn check(&self) {
        for (i, pair) in self.frames.windows(2).enumerate() {
            let (before, after) = (&pair[0], &pair[1]);
            if after.given.grew_from(&before.given) {
                continue;
            }
            let both = format!(
                "frame {} ({:?} -> {:?}):\n{}\n---\n{}",
                i + 1,
                before.step,
                after.step,
                before.screen.join("\n"),
                after.screen.join("\n"),
            );
            assert_eq!(
                after.mark.body, before.mark.body,
                "the body's height changed with nothing appended: {both}"
            );
            assert_eq!(
                after.mark.foot, before.mark.foot,
                "the foot moved with nothing appended: {both}"
            );
            assert_eq!(
                after.mark.spans, before.mark.spans,
                "a landed row's lines changed with nothing appended: {both}"
            );
        }
    }
}

/// A conversation of LANDED rows, long enough that the pane is full and following: a turn whose
/// text is only in a live pane is thrown away by the next one, so a fixture that wants a history
/// has to land the rows.
fn conversation() -> App {
    let hub = Hub::new("s");
    for i in 0..8u64 {
        let id = format!("s.{i}");
        hub.publish(testing::appended(&id, "user"));
        hub.publish(testing::content(
            &id,
            &format!(
                "prompt {i}: what does the ledger say about row {i}, and why - and which of the \
                 two readings of it did the daemon take, and where is that written down so the \
                 next reader can check it rather than take my word"
            ),
        ));
    }
    let mut a = app();
    a.clock(1_000);
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    a.screen(W, H);
    a
}

fn text(turn: &str, s: &str) -> SessionEvent {
    SessionEvent::Delta {
        turn_id: turn.into(),
        target: DeltaTarget::Text,
        text: s.into(),
    }
}

/// A step name built at run time, which `apply` takes by `&'static str` so a failure names the step.
fn named(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// The model's tool-call markup, streaming: the channel no row of the transcript shows.
fn writing(turn: &str, s: &str) -> SessionEvent {
    SessionEvent::Delta {
        turn_id: turn.into(),
        target: DeltaTarget::ToolCall,
        text: s.into(),
    }
}

fn started(turn: &str, id: &str, name: &str) -> SessionEvent {
    SessionEvent::ToolStarted {
        turn_id: turn.into(),
        call_id: id.into(),
        name: name.into(),
        access: Default::default(),
    }
}

fn finished(turn: &str, id: &str) -> SessionEvent {
    SessionEvent::ToolFinished {
        turn_id: turn.into(),
        call_id: id.into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload_digest: "fnv1a:1".into(),
        inline_bytes: 12,
        full_bytes: 12,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    }
}

/// A tool result row landing: the announcement, then its body.
fn result_row(r: &mut Replay, step: &'static str, id: &str) {
    r.apply(step, testing::appended(id, "tool_result"));
    let body = SessionEvent::TranscriptContent {
        item_id: id.into(),
        item: Box::new(TranscriptItem::ToolResult {
            call_id: "c".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "…276 lines…".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
        }),
    };
    r.apply(named(format!("the body of {id}")), body);
}

/// The answer a round streams, in one piece: the same words the round's row carries, which is
/// what lets the row take the pane's copy over (equality, by identity - see `TurnPane::a_row_holds`).
const ANSWER: &str = "I will check the ledger. Then the queue.";

/// One round of the turn, in the daemon's order: the answer streams, the call's markup streams,
/// the call is proposed, the round's ROW lands - which is where the pane's copy of the answer goes
/// - the round ends, the call runs, and its result row lands.
fn round(r: &mut Replay, n: u32, name: &str) {
    let turn = format!("t{n}");
    let call = format!("c{n}");
    r.apply(
        named(format!("round {n} starts")),
        testing::turn_started(&turn),
    );
    r.apply(
        named(format!("round {n}: its first line")),
        text(&turn, "I will check the ledger."),
    );
    r.apply(
        named(format!("round {n}: and its second")),
        text(&turn, " Then the queue.\n\n"),
    );
    // Nothing of the markup is content.
    r.apply(
        named(format!("round {n}: {call}'s markup starts")),
        writing(&turn, &format!("{{\"name\": \"{name}\", \"path\"")),
    );
    r.apply(
        named(format!("round {n}: {call}'s markup streams")),
        writing(&turn, ": \"/etc/hosts\"}"),
    );
    r.apply(
        named(format!("round {n}: {call} proposed")),
        testing::proposed_on(&turn, &call, name, "/etc/hosts"),
    );
    let row = format!("a{n}");
    r.apply(
        named(format!("round {n}: its row is announced")),
        testing::appended(&row, "assistant"),
    );
    let body = SessionEvent::TranscriptContent {
        item_id: row.clone(),
        item: Box::new(TranscriptItem::Assistant {
            text: ANSWER.into(),
            tool_calls: Vec::new(),
            truncated: false,
        }),
    };
    r.apply(named(format!("round {n}: the row's body")), body);
    r.apply(
        named(format!("round {n} ends")),
        testing::turn_finished_round(&turn),
    );
    r.apply(
        named(format!("round {n}: {call} starts")),
        started(&turn, &call, name),
    );
    r.apply(
        named(format!("round {n}: {call} reports")),
        SessionEvent::ToolProgress {
            turn_id: turn.clone(),
            call_id: call.clone(),
            note: "40 of 276 lines".into(),
        },
    );
    r.apply(
        named(format!("round {n}: {call} ends")),
        finished(&turn, &call),
    );
    result_row(
        r,
        named(format!("round {n}: {call}'s row lands")),
        &format!("r{n}"),
    );
}

/// The operator's row, on lab2x1: a prefill bar showing, then the first tool-call delta - and the
/// conversation's last line jumped up three rows for a `Writing a tool call …` row of its own.
/// This is the replay's first case and it is measured, not hypothetical.
///
/// Run at both rungs, because the two of them draw the work in flight through different doors: at
/// the head's default the pane draws a card per call, and at `conversation` (nothing the head made)
/// it draws the run marker instead - the two rows that come and go.
#[test]
fn a_turn_streamed_through_three_calls_never_moves_the_foot_with_nothing_appended() {
    for rung in [
        Visibility::starting(),
        Visibility::of(Profile::CONVERSATION),
    ] {
        let mut a = conversation();
        a.visibility = rung;
        let mut r = Replay::new(a);
        r.apply("the turn starts", testing::turn_started("t1"));
        r.apply("prefill 95%", testing::progress("t1"));
        round(&mut r, 1, "read");
        round(&mut r, 2, "bash");
        round(&mut r, 3, "todo");
        r.apply("the turn ends", testing::turn_ended("t3"));
        r.check();
    }
}

/// The call being written is a SEGMENT OF THE STATUS ROW - the choice for that source, because a
/// row of its own cannot reserve a height for something that goes away again. It was a transcript
/// row, one indented `⠹ writing a tool call · ctrl-x for the raw form` under the reply, which is
/// why the operator saw two status rows stacked and the conversation jump as it came and went.
#[test]
fn a_tool_call_being_written_is_a_status_segment_and_not_a_row() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::delta("t1", "I will check the ledger.\n\n"),
    )));
    let reading = a.screen(W, H);
    let before = mark(&a, &reading);
    a.apply(ServerFrame::Event(env(
        3,
        writing("t1", "{\"name\": \"read\", \"path\": \"/etc/ho"),
    )));
    let writing_screen = a.screen(W, H);
    // The premise: the row is the status row, the one above the composer's top edge.
    let edge = writing_screen
        .iter()
        .position(|r| r.trim_start().starts_with('╭'))
        .expect("a composer");
    let status = &writing_screen[edge - 1];
    assert!(
        status.contains("writing tool call `read` · 33 chars"),
        "the status row does not say which call is being written: {status:?}"
    );
    // And it is not also a row of the conversation, which is the whole of the defect.
    let conversation = &writing_screen[..edge - 1];
    assert!(
        !conversation.iter().any(|r| r.contains("writing")),
        "the call being written is still a row of its own:\n{}",
        writing_screen.join("\n")
    );
    // And nothing above the status row moved, nor grew.
    assert_eq!(
        mark(&a, &writing_screen).body,
        before.body,
        "the body grew for a call being written:\n{}",
        writing_screen.join("\n")
    );
    assert_eq!(mark(&a, &writing_screen).foot, before.foot);
    // The count moves with the markup, and only the count.
    a.apply(ServerFrame::Event(env(4, writing("t1", "sts\"}"))));
    let more = a.screen(W, H);
    assert!(
        more[edge - 1].contains("· 38 chars"),
        "the count does not follow the markup: {:?}",
        more[edge - 1]
    );
    assert_eq!(mark(&a, &more).body, before.body, "the count cost a row");
    // And at the proposal it goes with no row to take away.
    a.apply(ServerFrame::Event(env(
        5,
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    )));
    let proposed = a.screen(W, H);
    assert!(
        !proposed.iter().any(|r| r.contains("writing")),
        "the segment outlived the call being written:\n{}",
        proposed.join("\n")
    );
}

/// The name in the segment is read off the markup, and a half-received one is not a name.
#[test]
fn the_call_being_written_is_named_once_the_markup_has_named_it() {
    use crate::ui::transcript::call::written_name;
    assert_eq!(written_name("{\"name\": \"read\""), Some("read"));
    assert_eq!(written_name("{\"name\":\"bash\"}"), Some("bash"));
    assert_eq!(
        written_name("{\"name\": \"re"),
        None,
        "a half-received name"
    );
    assert_eq!(
        written_name("{\"path\": \"/etc/hosts\"}"),
        None,
        "no name yet"
    );
    assert_eq!(written_name("{\"name\": 3}"), None, "not a string");
}

/// The rung's count - `[1 tool call]` / `[N thinking lines]` - is drawn in the row the reply's air
/// already holds, so a run that starts work costs the frame no line. RESERVED, this source's
/// choice: the marker appears with the first call and goes when that call's row lands, and a row
/// of its own moved every line above it on both edges of that.
#[test]
fn the_run_marker_takes_the_air_row_and_costs_the_frame_none() {
    let mut a = conversation();
    // The rung the operator's screen is on: their messages and the model's answers, nothing the
    // head did - so the pane has no card for the call and the marker is the only thing it says
    // about the work in flight.
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::delta("t1", "I will check the ledger."),
    )));
    let alone = a.screen(W, H);
    let edge = alone
        .iter()
        .position(|r| r.trim_start().starts_with('╭'))
        .expect("a composer");
    // The premise: the reply is on the pane, one line, with its air under it.
    assert!(
        alone[..edge]
            .iter()
            .any(|r| r.contains("I will check the ledger."))
    );
    assert_eq!(
        alone[edge - 2].trim(),
        "",
        "the air the reply owes is not there:\n{}",
        alone.join("\n")
    );
    let before = mark(&a, &alone);
    // A call, proposed and running: the marker's whole life, and no row of the transcript yet.
    a.apply(ServerFrame::Event(env(
        3,
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    )));
    a.apply(ServerFrame::Event(env(4, started("t1", "c1", "read"))));
    let marked = a.screen(W, H);
    let at = marked
        .iter()
        .position(|r| r.contains("1 tool call"))
        .unwrap_or_else(|| panic!("no marker:\n{}", marked.join("\n")));
    // It IS the pane's last line - which is what taking the air means, said as the drawing's own
    // fact rather than as a row index, so a change to how many rows sit between the conversation
    // and the status row (`the-margin-above-the-status-line-stays`) cannot falsify it.
    assert_eq!(
        foot_row(&marked),
        Some(at),
        "the marker is not the pane's last line:\n{}",
        marked.join("\n")
    );
    assert_eq!(
        mark(&a, &marked).body,
        before.body,
        "the marker cost the frame a line:\n{}",
        marked.join("\n")
    );
    // And the counts moving inside that one row move nothing else - the thinking line joins it.
    a.apply(ServerFrame::Event(env(
        5,
        testing::reasoning("t1", "check the caller before the callee"),
    )));
    let counted = a.screen(W, H);
    assert!(
        counted.iter().any(|r| r.contains("thinking line")),
        "the count did not grow:\n{}",
        counted.join("\n")
    );
}

/// A warning the daemon raises while the reader follows adds NO row to the conversation: every live
/// warning is filed beside it (`App::note_beside`) and only `/notes` draws it. This is a SETTLE
/// POINT's cousin - the row is not drawn at all in the frame it arrives in - and the reason a
/// mid-history insert cannot happen while a session runs: the only door that anchors a row inside
/// the history is a restore, which replaces the whole buffer the frame is measured against.
#[test]
fn a_warning_raised_while_following_moves_nothing() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::delta("t1", "I will check the ledger."),
    )));
    let first = a.screen(W, H);
    let before = mark(&a, &first);
    a.apply(ServerFrame::Event(env(
        3,
        testing::warn("the daemon could not read the ledger"),
    )));
    let after = a.screen(W, H);
    assert!(
        !after
            .iter()
            .any(|r| r.contains("could not read the ledger")),
        "the warning was drawn as a row of the conversation:\n{}",
        after.join("\n")
    );
    assert_eq!(
        mark(&a, &after),
        before,
        "a warning moved the conversation:\n{}",
        after.join("\n")
    );
}

/// An edit's diff preview appears ONCE, at its settle point: the call finishes and the excerpt
/// arrives with it, so the block is content appended and never a block that opens under a call
/// still being written or one that closes again. And the row the preview turns into is the same
/// height, so replacing the card with the row moves nothing.
#[test]
fn a_calls_diff_preview_arrives_once_with_its_result_and_the_row_is_its_height() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed_on("t1", "c1", "edit", "crates/ui/src/diff.rs"),
    )));
    let proposed = a.screen(W, H);
    assert!(
        !proposed.iter().any(|r| r.contains("let d = diff_lines")),
        "a diff is previewed before the call has a result:\n{}",
        proposed.join("\n")
    );
    let before = mark(&a, &proposed);
    // The result, with the two sides of the change.
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 40,
            full_bytes: 40,
            spill: None,
            repairs: 0,
            edits: vec![letibot_transcript::ToolEditExcerpt {
                path: "crates/ui/src/diff.rs".into(),
                created: false,
                before_start: 22,
                after_start: 22,
                before_lines: 790,
                after_lines: 791,
                truncated: false,
                before: "pub fn render(old: &[&str]) -> Vec<String> {".into(),
                after: "pub fn render(old: &[&str]) -> Vec<String> {\n    let d = diff_lines(old, new);"
                    .into(),
                note: String::new(),
            }],
        },
    )));
    let drawn = a.screen(W, H);
    let preview: Vec<&String> = drawn
        .iter()
        .filter(|r| r.contains("let d = diff_lines"))
        .collect();
    assert_eq!(
        preview.len(),
        1,
        "the change is not previewed once:\n{}",
        drawn.join("\n")
    );
    // Content arrived, so the frame may grow - and the only growth is the diff's own lines.
    assert!(
        mark(&a, &drawn).body > before.body,
        "the diff preview drew nothing:\n{}",
        drawn.join("\n")
    );
    // The row that replaces the card draws the same change, once, and the card is gone.
    let with_card = mark(&a, &drawn).body;
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended("r1", "tool_result"),
    )));
    let body = SessionEvent::TranscriptContent {
        item_id: "r1".into(),
        item: Box::new(TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "edit".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "edited 1 file".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
        }),
    };
    a.apply(ServerFrame::Event(env(5, body)));
    let landed = a.screen(W, H);
    assert_eq!(
        landed
            .iter()
            .filter(|r| r.contains("let d = diff_lines"))
            .count(),
        1,
        "the change is drawn twice or not at all once its row lands:\n{}",
        landed.join("\n")
    );
    // The card left the pane as its row arrived: the trade is one row for the same rows, so the
    // frame grows by what the row appended and not by a second copy of the change.
    assert!(
        mark(&a, &landed).body >= with_card,
        "the row landing pulled the conversation up:\n{}",
        landed.join("\n")
    );
    assert!(
        mark(&a, &landed).body - with_card <= 2,
        "the row cost more than the card it replaced: {} -> {}\n{}",
        with_card,
        mark(&a, &landed).body,
        landed.join("\n")
    );
}
