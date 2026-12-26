//! The conversation's foot: between two frames a row moves only when content is appended.
//!
//! This is [`App::body_window`]'s stated invariant. Two sources were drawn as rows of their own and
//! had to move - the tool call being written (now a segment of the status row) and the run's count
//! (now drawn in a line the frame already has) - and the rest are pinned as they hold: a live card,
//! an edit's diff preview, a warning, and the streaming tail's own re-measure.
//!
//! The instrument is a recorded streaming turn applied one event at a time, a frame drawn after
//! each, and four POSITIONS read off every frame: the body's height, the history's, every landed
//! row's first line and height, and the glass row of the conversation's last line. The rule is the
//! brief's, and it is checked on EVERY frame, not only the quiet ones:
//!
//! - a frame whose event carries no content must leave all four exactly as they were;
//! - a frame that does carry content may only move the foot DOWN, a landed row may only APPEND
//!   (the rows before it keep their lines, a new row starts at the old end or one separator past
//!   it, and the history ends exactly at its last row);
//! - and a call's whole life - proposed, started, progressing, finished, its row landed - may cost
//!   the frame exactly the lines of the row it appends, and nothing else. That last one is
//!   [`Replay::settle`], and it is what a transient that comes and goes has to survive.

use super::*;

const W: usize = 100;
const H: usize = 24;

/// What one frame left of the conversation. Positions only - a spinner's glyph and a count's number
/// change without moving anything, so nothing here reads the words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mark {
    /// Every line of the body: the history, its separators, the live pane and the echo.
    body: usize,
    /// The lines the HISTORY drew - every landed row and the separators between them.
    hist: usize,
    /// Each landed row's first line and how many lines it drew, in row order.
    spans: Vec<(usize, usize, usize)>,
    /// `body` less the history, less the MARGIN and less the marker's own row: the live pane's own
    /// lines. This is where a transient lives, and the number a card or a count may not add to.
    ///
    /// The margin is a line of the body and not of either side: the window gives one row up for it
    /// (`window = room - 1`), so `body_len` carries it and neither the history nor the pane does.
    /// Counting it as the pane's is how a correct frame reads as a call that left a line behind.
    pane: usize,
    /// 1 while the frame keeps the row `App::marker_row` reserves for the run's marker, and 0
    /// otherwise. That row is the FRAME's: it is neither the history's nor the pane's, and it is
    /// there whether or not a marker is drawn in it.
    marker: usize,
    /// 1 while the frame PAINTED the counts in that row (`App::marker_drawn`). It bills the frame's own
    /// blank under the history - a row neither the history nor the pane drew - so `pane` stays the
    /// pane's OWN lines: measured 2026-12-03 at 100x24, a reply's line plus its trailing air reads 2
    /// with this term and 3 without, so the air the pane pushed is never hidden behind it.
    air: usize,
    /// The glass row the conversation's last line was drawn on.
    foot: Option<usize>,
}

/// What an event is allowed to do to the frame. Read off the EVENT and not off the frame's own
/// numbers, which is the whole point: a row that opens or settles cannot excuse itself by having
/// moved something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grows {
    /// Nothing of the conversation: the frame is the frame before it.
    Nothing,
    /// The model's words, a row arriving, or a call proposed (its card enters the pane).
    Content,
}

fn grows(e: &SessionEvent) -> Grows {
    match e {
        // The model's own text and thinking, streaming into the pane. Content - and the one thing
        // that is allowed to re-measure itself as it grows.
        SessionEvent::Delta {
            target: DeltaTarget::Text | DeltaTarget::Reasoning,
            ..
        } => Grows::Content,
        // A row announced, or its body arriving.
        SessionEvent::TranscriptAppended { .. } | SessionEvent::TranscriptContent { .. } => {
            Grows::Content
        }
        // A call proposed: the pane gains its card and the run's count. Both are rows - the count
        // stands in the row the frame reserved for it, under the reply's air - and that seat is what
        // [`Replay::settle`] bills.
        SessionEvent::ToolCallProposed { .. } => Grows::Content,
        // Started, progressing, finished, the round's end, the turn's end, the prefill, a warning:
        // not one line of content between them, so the frame must not move.
        _ => Grows::Nothing,
    }
}

fn mark(a: &App, screen: &[String]) -> Mark {
    let hist = a.hist_lines.len();
    // The margin: the blank row between the conversation and the status row. The layout keeps
    // exactly one, in every state, so it is the blank directly above the status row.
    let margin = margin_row(screen);
    let marker = usize::from(a.marker_row);
    let air = usize::from(a.marker_row && a.marker_drawn);
    Mark {
        body: a.body_len,
        hist,
        pane: a.body_len.saturating_sub(hist + margin + marker + air),
        marker,
        air,
        spans: a.spans.iter().map(|s| (s.row, s.at, s.lines)).collect(),
        foot: foot_row(screen),
    }
}

/// 1 if the body's last row is the margin the window gives up, which is the blank row directly
/// above the status row. Never more: the layout keeps exactly one, so a band is a defect the
/// other assertions catch.
fn margin_row(screen: &[String]) -> usize {
    let edge = screen
        .iter()
        .position(|r| r.trim_start().starts_with('╭'))
        .unwrap_or(screen.len());
    usize::from(edge >= 2 && screen[edge - 2].trim().is_empty())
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

/// One frame, with what its event was allowed to do.
struct Frame {
    step: &'static str,
    grows: Grows,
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
            grows: Grows::Nothing,
            mark: mark(&app, &screen),
            screen,
        }];
        Replay { app, frames }
    }

    /// Apply one event and draw one frame. `mark` is the frame's own number, returned so a caller
    /// can bill a call's whole life to the row it appended.
    fn apply(&mut self, step: &'static str, event: SessionEvent) -> usize {
        let grown = grows(&event);
        let seq = self.app.seq;
        self.app.apply(ServerFrame::Event(env(seq + 1, event)));
        let screen = self.app.screen(W, H);
        self.frames.push(Frame {
            step,
            grows: grown,
            mark: mark(&self.app, &screen),
            screen,
        });
        self.frames.len() - 1
    }

    fn at(&self, i: usize) -> &Mark {
        &self.frames[i].mark
    }

    /// A call's whole life, in the two facts it is made of.
    ///
    /// The first is that the TRADE IS ZERO: once the call's row has landed, the body is exactly the
    /// history's lines and the frame's own - the pane holds nothing of the call. That is the strongest
    /// form of *the card came and went and cost nothing*, and it catches every leftover: a card left
    /// behind, a count that stayed, the air under either, and the separator the frame keeps for a pane
    /// that drew something. The frame's own are the TWO rows the run's marker owns while it is
    /// drawn: the air the reply ends with (`Mark::air`) and the row under it (`Mark::marker`) - one
    /// of them when no marker is drawn, since the air is then the margin itself. Neither is the
    /// history's or the pane's, and both are `Mark::pane`'s subtraction.
    ///
    /// The second is that `hist_from` - the frame just after the round's answer moved into its own
    /// row - to the end, the history grew by exactly the lines of the row that landed.
    fn settle(&self, hist_from: usize, what: &str) {
        let end = self.frames.len() - 1;
        let a = self.at(end);
        assert_eq!(
            a.pane,
            0,
            "{what}: the pane still holds {} line(s) after the call's row landed\n{}",
            a.pane,
            self.frames[end].screen.join("\n"),
        );
        assert_eq!(
            a.body,
            a.hist + margin_row(&self.frames[end].screen) + a.marker + a.air,
            "{what}: the body is not the history, its margin and the marker's two rows\n{}",
            self.frames[end].screen.join("\n"),
        );
        let appended = self.appended_since(hist_from);
        let (h, a) = (self.at(hist_from), self.at(end));
        assert_eq!(
            a.hist,
            h.hist + appended,
            "{what}: the history grew {} line(s) where its rows append {appended}\n{}\n---\n{}",
            a.hist.saturating_sub(h.hist),
            self.frames[hist_from].screen.join("\n"),
            self.frames[end].screen.join("\n"),
        );
    }

    /// The lines the rows that landed since frame `before` drew, with the separators the walk put
    /// between them - read off the drawing, not off the events.
    fn appended_since(&self, before: usize) -> usize {
        let old = &self.at(before).spans;
        let new = &self.at(self.frames.len() - 1).spans;
        let end = |spans: &[(usize, usize, usize)]| {
            spans.last().map(|(_, at, lines)| at + lines).unwrap_or(0)
        };
        end(new).saturating_sub(end(old))
    }

    /// Every frame pair, checked. The first pair that is not what the brief allows is reported with
    /// both screens.
    fn check(&self) {
        for (i, pair) in self.frames.windows(2).enumerate() {
            let (before, after) = (&pair[0], &pair[1]);
            let both = || {
                format!(
                    "frame {} ({:?} -> {:?}):\n{}\n---\n{}",
                    i + 1,
                    before.step,
                    after.step,
                    before.screen.join("\n"),
                    after.screen.join("\n"),
                )
            };
            // A row that has landed keeps its lines, whatever the frame did - the frame may add
            // below it and never above it.
            for (b, a) in before.mark.spans.iter().zip(after.mark.spans.iter()) {
                assert_eq!(
                    (b.0, b.1, b.2),
                    (a.0, a.1, a.2),
                    "a landed row moved with nothing appended to it: {}",
                    both()
                );
            }
            // And the bottom never goes up on a frame that landed nothing. The one frame it may
            // shrink on is a row LANDING: the pane's copy of that content leaves as the row takes
            // it over, and the pane's copy carries air - the blank under a running reply and the
            // frame's own separator - that the row does not. Measured over the whole replay, the
            // net of those trades is still the history's own growth, which is why the last check in
            // this file is a call's whole life rather than any one frame of it.
            if after.mark.hist == before.mark.hist {
                assert!(
                    after.mark.body >= before.mark.body,
                    "the body shrank with nothing landing: {} -> {} (history {} -> {}, pane {} -> {}) {}",
                    before.mark.body,
                    after.mark.body,
                    before.mark.hist,
                    after.mark.hist,
                    before.mark.pane,
                    after.mark.pane,
                    both()
                );
            }
            if after.grows == Grows::Nothing {
                assert_eq!(
                    (after.mark.body, after.mark.hist),
                    (before.mark.body, before.mark.hist),
                    "an event with no content in it moved the conversation: {}",
                    both()
                );
                assert_eq!(after.mark.spans, before.mark.spans, "{}", both());
                assert_eq!(
                    after.mark.foot,
                    before.mark.foot,
                    "an event with no content in it moved the foot: {}",
                    both()
                );
                continue;
            }
            // The pane may only give lines up to the history: a card grows, a card goes, the reply
            // moves into its row - and never the other way round, because a pane that gained a line
            // it did not have content for is the jump this file is about.
            if after.mark.hist == before.mark.hist {
                assert!(
                    after.mark.pane >= before.mark.pane,
                    "the pane lost a line without landing a row: {} -> {} {}",
                    before.mark.pane,
                    after.mark.pane,
                    both()
                );
            }
            // Content: rows may only be appended, and the history must end exactly at its last row.
            assert!(
                after.mark.spans.len() >= before.mark.spans.len(),
                "a row left the history: {}",
                both()
            );
            let mut prev_end = before.mark.hist;
            for (_, at, lines) in after.mark.spans.iter().skip(before.mark.spans.len()) {
                assert!(
                    *at >= prev_end && *at <= prev_end + 1,
                    "an appended row started at {at}, not at the history's end ({prev_end}) or one \
                     separator past it: {}",
                    both()
                );
                assert!(*lines >= 1, "an appended row drew no lines: {}", both());
                prev_end = at + lines;
            }
            if !after.mark.spans.is_empty() {
                let (_, at, lines) = after.mark.spans[after.mark.spans.len() - 1];
                assert_eq!(
                    after.mark.hist,
                    at + lines,
                    "the history drew lines past its last row: {}",
                    both()
                );
            }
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
        holds: None,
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
            blobs: Vec::new(),
        }),
    };
    r.apply(named(format!("the body of {id}")), body);
}

/// One round of the turn, in the daemon's order: the answer streams, the call's markup streams, the
/// call is proposed, the round's ROW lands - which is where the pane's copy of the answer goes - the
/// round ends, the call runs, and its result row lands. The call's whole life is billed to its row.
fn round(r: &mut Replay, n: u32, name: &str) {
    let turn = format!("t{n}");
    let call = format!("c{n}");
    r.apply(
        named(format!("round {n} starts")),
        testing::turn_started(&turn),
    );
    r.apply(
        named(format!("round {n}: it thinks")),
        testing::reasoning(&turn, "check the caller before the callee"),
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
    // The round's thinking lands as its own row before the answer does, and the pane hands its
    // copy over on the same event - which is why the pane's block is not what a frame loses.
    let thinks = format!("k{n}");
    r.apply(
        named(format!("round {n}: its thought is announced")),
        testing::appended(&thinks, "reasoning"),
    );
    let thought = SessionEvent::TranscriptContent {
        item_id: thinks.clone(),
        item: Box::new(TranscriptItem::Reasoning {
            text: "check the caller before the callee".into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        }),
    };
    r.apply(named(format!("round {n}: the thought's body")), thought);
    let row = format!("a{n}");
    r.apply(
        named(format!("round {n}: its row is announced")),
        testing::appended(&row, "assistant"),
    );
    let body = SessionEvent::TranscriptContent {
        item_id: row.clone(),
        item: Box::new(TranscriptItem::Assistant {
            text: "I will check the ledger. Then the queue.".into(),
            tool_calls: Vec::new(),
            truncated: false,
        }),
    };
    r.apply(named(format!("round {n}: the row's body")), body);
    // The answer has moved out of the pane into its row, so the history's bill starts here -
    // anything earlier would charge the call for the reply's hand-over.
    let hist_from = r.frames.len() - 1;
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
    r.settle(hist_from, &format!("round {n}, {call}"));
}

/// One round with no answer at all: the model went straight to a call. This is the case the run's
/// count has no reply to hug, and the one a card has no text above it.
fn bare_round(r: &mut Replay, n: u32, name: &str) {
    let turn = format!("t{n}");
    let call = format!("c{n}");
    r.apply(
        named(format!("bare round {n} starts")),
        testing::turn_started(&turn),
    );
    let before = r.frames.len() - 1;
    r.apply(
        named(format!("bare round {n}: {call} proposed")),
        testing::proposed_on(&turn, &call, name, "/etc/hosts"),
    );
    r.apply(
        named(format!("bare round {n}: {call} starts")),
        started(&turn, &call, name),
    );
    r.apply(
        named(format!("bare round {n}: {call} reports")),
        SessionEvent::ToolProgress {
            turn_id: turn.clone(),
            call_id: call.clone(),
            note: "40 of 276 lines".into(),
        },
    );
    r.apply(
        named(format!("bare round {n}: {call} ends")),
        finished(&turn, &call),
    );
    result_row(
        r,
        named(format!("bare round {n}: {call}'s row lands")),
        &format!("r{n}"),
    );
    r.settle(before, &format!("bare round {n}, {call}"));
    r.apply(
        named(format!("bare round {n} ends")),
        testing::turn_finished_round(&turn),
    );
}

/// The operator's row, on lab2x1: a prefill bar showing, then the first tool-call delta - and the
/// conversation's last line jumped up three rows for a `Writing a tool call …` row of its own.
/// This is the replay's first case and it is measured, not hypothetical.
///
/// Run at both rungs, because the two of them draw the work in flight through different doors: at
/// the head's default the pane draws a card per call, and at `conversation` (nothing the head made)
/// it draws the run's count instead - the two rows that come and go.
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

/// The brief's first source, on its own: a round with no reply at all. The card opens when the call
/// is proposed, does not grow while it runs, and settles into a row of exactly its own height. Every
/// frame between is a frame with no content in it, so the instrument checks all of them.
#[test]
fn the_tool_rows_card_opens_and_settles_without_costing_a_line() {
    for rung in [
        Visibility::starting(),
        Visibility::of(Profile::CONVERSATION),
    ] {
        let mut a = conversation();
        a.visibility = rung;
        let mut r = Replay::new(a);
        r.apply("the turn starts", testing::turn_started("t1"));
        bare_round(&mut r, 1, "read");
        bare_round(&mut r, 2, "bash");
        r.check();
    }
}

/// The run's count in a round with nothing to hug: on the rung that hides the head's own rows there
/// is no reply and no card, so the count has nothing above it but the air the reply would end with.
///
/// THE COST IS TWO ROWS, and this renames the base's `..._hugs_the_line_above_and_costs_nothing`
/// because that zero was not free: the base reached it by GLUING the counts onto the end of the last
/// speech line - wherever that line happened to stop, which is the operator's `[21 thinking lines]`
/// two thirds across a wide pane. A count that stands UNDER its air needs both: the air row, which a
/// quiet frame spends as the margin, and a row of its own, and then the margin again. So `body` grows
/// by exactly two when the first call arrives with nothing above the counts - and everything ABOVE
/// them stays where it was (`hist` is untouched and no landed row moves), which is the invariant
/// that still has to hold: the counts' own appearance is what the rows are.
///
/// The reviewer of the first cut read the missing equality as a measurement deleted. It is not: it is
/// the number the fix changes, so it is asserted positively here, and the review's cheaper shape was
/// measured and does not hold (see `App::marker_row`'s note).
#[test]
fn a_count_with_no_line_under_it_takes_the_frames_own_row_and_costs_it_two_lines() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    let quiet = r.frames.len() - 1;
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    let marked = &r.frames[r.frames.len() - 1];
    assert!(
        marked.screen.iter().any(|row| row.contains("1 tool call")),
        "the count is not drawn at all:\n{}",
        marked.screen.join("\n")
    );
    assert_eq!(
        marked.mark.body,
        r.at(quiet).body + 2,
        "the count did not cost the frame the air above it and the row it stands in:\n{}",
        marked.screen.join("\n")
    );
    assert_eq!(
        marked.mark.hist,
        r.at(quiet).hist,
        "the count added a line to the history:\n{}",
        marked.screen.join("\n")
    );
    // Nothing above the counts moved, and they are the conversation's last line - the row above the
    // margin - starting at that row's own left edge, the column the prose above it is set at.
    assert_eq!(
        marked.mark.spans,
        r.at(quiet).spans,
        "the count moved a landed row:\n{}",
        marked.screen.join("\n")
    );
    let counts_at = the_markers_own_row(&marked.screen, "1 tool call", "the count");
    assert_eq!(
        foot_row(&marked.screen),
        Some(counts_at),
        "the count is not the conversation's last line:\n{}",
        marked.screen.join("\n")
    );
    let status = status_row(&marked.screen).expect("a composer");
    assert_eq!(
        counts_at + 2,
        status,
        "the counts are not two rows above the status row, with their margin between:\n{}",
        marked.screen.join("\n")
    );
    assert!(
        marked.screen[status - 1].trim().is_empty(),
        "the margin under the counts is gone:\n{}",
        marked.screen.join("\n")
    );
    r.check();
}

/// A word longer than the pane re-wraps the tail as it streams, and a re-measure may only APPEND:
/// the line the tail was on stays where it is, the rows above it keep their lines, and the frame
/// grows by the wrapped line and nothing else.
#[test]
fn a_streaming_tail_remeasured_only_appends() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    // Short enough to sit on one line at 100 columns.
    r.apply("a short opening", text("t1", "reading "));
    let one_line = r.frames.len() - 1;
    // The same paragraph, now twice the pane's width: the tail must wrap, not shrink.
    r.apply(
        "and a long word that wraps",
        text(
            "t1",
            "the ledger and the queue and the cache and the prefix and the tail of it, and \
             the second reading of the same rows, and the third",
        ),
    );
    let wrapped = &r.frames[r.frames.len() - 1];
    assert!(
        wrapped.mark.body > r.at(one_line).body,
        "the wrap drew nothing new:\n{}",
        wrapped.screen.join("\n")
    );
    assert_eq!(
        wrapped.mark.spans,
        r.at(one_line).spans,
        "the wrap moved a landed row:\n{}",
        wrapped.screen.join("\n")
    );
    assert_eq!(
        wrapped.mark.hist,
        r.at(one_line).hist,
        "the wrap wrote into the history:\n{}",
        wrapped.screen.join("\n")
    );
    // Two more deltas that change no row's wrapping cost nothing at all.
    let quiet = wrapped.mark.body;
    r.apply("and a full stop", text("t1", "."));
    r.apply("and another", text("t1", "."));
    assert_eq!(
        r.at(r.frames.len() - 1).body,
        quiet,
        "the tail's own re-measure moved the frame:\n{}",
        r.frames.last().expect("a frame").screen.join("\n")
    );
    r.check();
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
        mark(&a, &writing_screen),
        before,
        "an event with no content in it moved the conversation:\n{}",
        writing_screen.join("\n")
    );
    // The count moves with the markup, and only the count.
    a.apply(ServerFrame::Event(env(4, writing("t1", "sts\"}"))));
    let more = a.screen(W, H);
    assert!(
        more[edge - 1].contains("· 38 chars"),
        "the count does not follow the markup: {:?}",
        more[edge - 1]
    );
    assert_eq!(mark(&a, &more), before, "the count cost a row");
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

/// The tool row's own fold: the live card is ONE line in every state it passes through - proposed,
/// running, with a note, finished - and its body arrives with the row that replaces it, so the card
/// never opens and never folds while it is on the screen. That was the fold's whole defect: a
/// running call drew one line and a finished one three (the payload's size, the diff), so the card
/// grew under the reader and shrank again when its row landed.
#[test]
fn the_live_cards_fold_is_the_same_one_line_in_every_state() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    )));
    let mut heights: Vec<(usize, usize)> = Vec::new();
    for (i, e) in [
        started("t1", "c1", "read"),
        SessionEvent::ToolProgress {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            note: "40 of 276 lines".into(),
        },
        finished("t1", "c1"),
    ]
    .into_iter()
    .enumerate()
    {
        a.apply(ServerFrame::Event(env(3 + i as u64, e)));
        let screen = a.screen(W, H);
        let card: Vec<&String> = screen
            .iter()
            .filter(|r| r.contains("Read") || r.contains("Reading"))
            .collect();
        assert_eq!(
            card.len(),
            1,
            "the card is not one line at step {i}:\n{}",
            screen.join("\n")
        );
        heights.push((i, mark(&a, &screen).body));
    }
    // The two frames that carry no content did not move the frame at all, and the card's own line
    // is the same line in each: a card that folded would show here as a body that changed.
    assert_eq!(
        heights[0].1, heights[1].1,
        "the card grew for a note: {heights:?}"
    );
    assert_eq!(
        heights[1].1, heights[2].1,
        "the card grew when the call finished: {heights:?}"
    );
}

/// The run's count over a reply is drawn in a row of its OWN, above the answer it belongs to - and
/// costs the frame exactly one row more than the glued shape, which is what this asserts and what it
/// is named for. The frame's air under the history is the row above the counts and is kept whether or
/// not a marker is drawn; the MARGIN is the blank under the pane, so a count changing inside its row
/// moves nothing.
#[test]
fn the_run_marker_stands_under_the_airs_row_and_costs_the_frame_one_line() {
    let mut a = conversation();
    // The rung that keeps the counts and hides the rows they count: the pane then has no card to
    // draw for the call, and the marker is the only thing it says about the work in flight.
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
    // It stands in its own row over the reply - where the thinking happened - with the frame's air
    // above it and the reply's last line below it, which is what "the counts stand under their air"
    // means now, said as the drawing's own fact rather than as a row index.
    let reply = marked
        .iter()
        .position(|r| r.contains("I will check the ledger."))
        .unwrap_or_else(|| panic!("no reply:\n{}", marked.join("\n")));
    assert!(
        at < reply,
        "the marker is not above the reply it counts for:\n{}",
        marked.join("\n")
    );
    assert!(
        at > 0 && marked[at - 1].trim().is_empty(),
        "the frame's air is not the row above the counts:\n{}",
        marked.join("\n")
    );
    assert_eq!(
        mark(&a, &marked).body,
        before.body + 1,
        "the marker did not cost the frame the one row it stands in:\n{}",
        marked.join("\n")
    );
    // And the counts' row is not a pane line: `Mark::pane` bills the frame's blank under the history,
    // so the residue here is the reply's own line and the air the PANE pushed under it - 2. Measured
    // 2026-12-03 at 100x24: without that term this frame reads 3, so the pane's air is counted in
    // both readings and cannot hide behind it.
    assert_eq!(
        mark(&a, &marked).pane,
        2,
        "the pane's own lines are not the reply and its air:\n{}",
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
    // The count grew and the frame did not: a number is not a line.
    assert_eq!(
        mark(&a, &counted).body,
        before.body + 1,
        "the thinking count cost the frame a line:\n{}",
        counted.join("\n")
    );
}

/// A warning the daemon raises while the reader follows adds NO row to the conversation: every live
/// warning is filed beside it (`App::note_beside`) and only `/notes` draws it.
///
/// This is the door that does NOT draw, and it is here on purpose: the ask named a notice inserted
/// mid-history as a source, and this is the answer - a live session has no such door. The one that
/// anchors a row inside the history is a RESTORE (`ServerFrame::Hello`/`Resync`), which replaces the
/// whole buffer the frame is measured against, so rows below a restored note are not shifted by it:
/// they are re-drawn from a new buffer. What a live session can insert is a row, at the tail, which
/// is an append and is what the replay bills.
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
/// arrives with it, so the block belongs to the ROW - the pane draws a call's head only - and the
/// row that replaces the card draws the change once. The call's whole life costs the frame exactly
/// the row it appended, which is the trade the ask wanted RESERVED to zero.
#[test]
fn a_calls_diff_preview_arrives_once_with_its_result_and_the_row_is_its_cost() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    let started_screen = a.screen(W, H);
    let before = mark(&a, &started_screen);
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
    // The pane draws a call's HEAD and never its body: the diff is the row's, and it lands with it.
    assert!(
        !drawn.iter().any(|r| r.contains("let d = diff_lines")),
        "the diff is drawn in the pane, where it will move when the row lands:\n{}",
        drawn.join("\n")
    );
    let row = "r1";
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended(row, "tool_result"),
    )));
    let body = SessionEvent::TranscriptContent {
        item_id: row.into(),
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
            blobs: Vec::new(),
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
    // The pane gave back exactly what the card took, and the history grew by exactly the row.
    assert_eq!(
        mark(&a, &landed).pane,
        before.pane,
        "the card did not give its lines back: {} -> {}\n{}",
        before.pane,
        mark(&a, &landed).pane,
        landed.join("\n")
    );
}

/// The glass row of the STATUS ROW: the one directly above the composer's top edge. The foot's own
/// layout is read against it, so a test can say where the conversation ends without counting the
/// header and the composer.
fn status_row(screen: &[String]) -> Option<usize> {
    screen
        .iter()
        .position(|r| r.trim_start().starts_with('╭'))
        .map(|edge| edge.saturating_sub(1))
}

/// The glass row the frame drew `needle` on.
fn row_with(screen: &[String], needle: &str) -> Option<usize> {
    screen.iter().position(|r| r.contains(needle))
}

/// The column a row's own text starts in: its first non-blank cell. The conversation is set in from
/// the terminal's edge (the gutter), so "the left edge" is read off a drawing rather than assumed.
fn left_edge(row: &str) -> Option<usize> {
    row.chars().position(|c| !c.is_whitespace())
}

/// Where the run marker is DRAWN, as `(row, column)` - found by its own opening bracket before the
/// words, so a marker glued to the end of a line answers its real column and not the line's.
fn marker_at(screen: &[String], needle: &str) -> Option<(usize, usize)> {
    let y = row_with(screen, needle)?;
    let at = screen[y].find(needle)?;
    Some((y, screen[y][..at].rfind('[')?))
}

/// The marker is on a row of its OWN, at the left edge of the conversation: nothing but blanks in
/// front of it, and its bracket is the first thing on the row. This is the defect the operator
/// reported on 2026-12-03 - `[21 thinking lines]` drawn around two thirds across a wide pane,
/// because it was GLUED to the last line the walk drew - so every frame of a marker is checked for
/// the column, not just for the words (`row_with` would pass on a glued marker).
fn the_markers_own_row(screen: &[String], needle: &str, what: &str) -> usize {
    let (y, col) = marker_at(screen, needle)
        .unwrap_or_else(|| panic!("{what}: no marker:\n{}", screen.join("\n")));
    assert_eq!(
        left_edge(&screen[y]),
        Some(col),
        "{what}: the marker is not the first thing on its row - it starts at column {col} of a row\
         that starts at {:?}:\n{}",
        left_edge(&screen[y]),
        screen.join("\n")
    );
    assert!(
        screen[y][col..].starts_with('['),
        "{what}: the marker does not open its row with its own bracket:\n{}",
        screen.join("\n")
    );
    y
}

/// The marker's row, as the layout fixes it: its own row under a blank air, above the margin blank on
/// `status - 1`, and at the conversation's left edge. Below it sits whatever the pane draws - the
/// answer it preceded - so the marker is never the last row once text streams.
fn at_the_foot(f: &Frame, marker: usize, what: &str) {
    let status = status_row(&f.screen)
        .unwrap_or_else(|| panic!("{what}: no composer\n{}", f.screen.join("\n")));
    assert!(
        marker + 2 <= status,
        "{what}: the marker is not above the margin, two rows short of the status row:\n{}",
        f.screen.join("\n")
    );
    assert!(
        f.screen[status - 1].trim().is_empty(),
        "{what}: the margin under the marker is gone:\n{}",
        f.screen.join("\n")
    );
    // And the row it is on is its own: nothing in front of the counts but the conversation's own
    // left edge, never a line it was glued to.
    let first = left_edge(&f.screen[marker]).unwrap_or(0);
    assert!(
        f.screen[marker][first..].starts_with('['),
        "{what}: the marker is not at the left edge of its own row:\n{}",
        f.screen.join("\n")
    );
    // The air the marker stands under is blank: the frame's own blank under the history.
    assert!(
        marker > 0 && f.screen[marker - 1].trim().is_empty(),
        "{what}: the air above the marker is gone:\n{}",
        f.screen.join("\n")
    );
}

/// The operator's own sequence, on the rung that hides the working: a reply with thinking, then the
/// first tool call. The count is drawn in its OWN row above the answer text - where the thinking
/// happened - under the frame's blank under the history, so the pane's count and the walk's marker
/// are one row, and a hidden row landing costs nothing.
///
/// At the base the walk drew its marker as a line of its own behind a separator, on the frame the
/// run's first hidden row landed: the `[ ]` block lifted, the reply moved down with it and the frame
/// grew two lines. That frame is `its thought is announced`, and it draws nothing at all.
#[test]
fn a_run_marker_is_drawn_in_the_row_the_reply_ends_with() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply(
        "it thinks",
        testing::reasoning("t1", "check the caller before the callee"),
    );
    r.apply("its reply", text("t1", "I will check the ledger."));
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    // The pane's own count, above the reply it belongs to: its own row over the text, at the left
    // edge of the conversation, with the margin under the pane.
    let pane = r.frames.len() - 1;
    let marker = row_with(&r.frames[pane].screen, "tool call")
        .unwrap_or_else(|| panic!("no count:\n{}", r.frames[pane].screen.join("\n")));
    at_the_foot(&r.frames[pane], marker, "the pane's count");
    let reply = row_with(&r.frames[pane].screen, "I will check the ledger.")
        .unwrap_or_else(|| panic!("no reply:\n{}", r.frames[pane].screen.join("\n")));
    assert!(
        marker < reply,
        "the counts are not above the answer they precede:\n{}",
        r.frames[pane].screen.join("\n")
    );
    // The round's thought lands. It is HIDDEN at this rung, so it draws no line - and the run's
    // marker is the WALK's now, drawn in the row the count already had.
    let thought = r.apply(
        "its thought is announced",
        testing::appended("k1", "reasoning"),
    );
    assert_eq!(
        r.at(thought),
        r.at(pane),
        "a hidden row moved the conversation:\n{} \n---\n{}",
        r.frames[pane].screen.join("\n"),
        r.frames[thought].screen.join("\n")
    );
    assert_eq!(
        row_with(&r.frames[thought].screen, "tool call"),
        Some(marker),
        "the marker left the row it was drawn in:\n{}",
        r.frames[thought].screen.join("\n")
    );
    let body = r.apply(
        "its thought's body",
        SessionEvent::TranscriptContent {
            item_id: "k1".into(),
            item: Box::new(TranscriptItem::Reasoning {
                text: "check the caller before the callee".into(),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            }),
        },
    );
    // The thought came BEFORE the reply, so its count stands above the reply while it streams, and
    // the foot keeps only the call that came after it: nothing reorders when the reply's row lands.
    let screen = &r.frames[body].screen;
    let thought_at = row_with(screen, "[1 thinking line]")
        .unwrap_or_else(|| panic!("no thought count:\n{}", screen.join("\n")));
    let prose = row_with(screen, "I will check the ledger")
        .unwrap_or_else(|| panic!("{}", screen.join("\n")));
    assert!(thought_at < prose, "{}", screen.join("\n"));
    let foot = row_with(screen, "tool call").expect("the call's count");
    assert!(
        !screen[foot].contains("thinking"),
        "the thought is counted twice:\n{}",
        screen.join("\n")
    );
    at_the_foot(&r.frames[body], foot, "the pane's count");
    r.check();
}

/// A number is not a line: the marker's count moving from one call to two changes what the row says
/// and nothing about the frame.
#[test]
fn the_run_markers_count_changing_moves_nothing() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply("its reply", text("t1", "I will check the ledger."));
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    let one = r.frames.len() - 1;
    let marker = row_with(&r.frames[one].screen, "1 tool call")
        .unwrap_or_else(|| panic!("no count:\n{}", r.frames[one].screen.join("\n")));
    let two = r.apply(
        "c2 proposed",
        testing::proposed_on("t1", "c2", "bash", "cargo test"),
    );
    let screen = &r.frames[two].screen;
    assert!(
        screen.iter().any(|r| r.contains("2 tool calls")),
        "the count did not grow:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        r.at(two),
        r.at(one),
        "the count moved the conversation:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        row_with(screen, "2 tool calls"),
        Some(marker),
        "the count moved its own row:\n{}",
        screen.join("\n")
    );
    at_the_foot(&r.frames[two], marker, "the marker's count");
    r.check();
}

/// The whole of the operator's turn, to its end: the marker's row is its own row above the answer
/// and the margin is the blank under the pane in EVERY frame - drawn by the pane at first, then by
/// the walk, then gone with the work. Whatever the marker does, the margin stays where it is.
#[test]
fn the_run_markers_row_stays_at_the_foot_through_the_whole_turn() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply(
        "it thinks",
        testing::reasoning("t1", "check the caller before the callee"),
    );
    r.apply("its reply", text("t1", "I will check the ledger."));
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    let from = r.frames.len() - 1;
    r.apply(
        "its thought is announced",
        testing::appended("k1", "reasoning"),
    );
    r.apply(
        "its thought's body",
        SessionEvent::TranscriptContent {
            item_id: "k1".into(),
            item: Box::new(TranscriptItem::Reasoning {
                text: "check the caller before the callee".into(),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            }),
        },
    );
    r.apply("the row is announced", testing::appended("a1", "assistant"));
    r.apply(
        "the row's body",
        SessionEvent::TranscriptContent {
            item_id: "a1".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "I will check the ledger.".into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    );
    r.apply("the round ends", testing::turn_finished_round("t1"));
    r.apply("c1 starts", started("t1", "c1", "read"));
    result_row(&mut r, "c1's row lands", "r1");
    r.apply("the turn ends", testing::turn_ended("t1"));
    // The row the marker is on, frame by frame: it is the transcript's last row every time, and the
    // margin under it is never taken.
    for f in &r.frames[from..] {
        match row_with(&f.screen, "tool call") {
            Some(marker) => at_the_foot(f, marker, f.step),
            // The marker has gone - the work it counted is in rows now - and the row it was drawn in
            // is the frame's own air, still above the margin.
            None => {
                let status = status_row(&f.screen).expect("a composer");
                assert!(
                    f.screen[status - 1].trim().is_empty(),
                    "{}: the margin under the marker's row is gone:\n{}",
                    f.step,
                    f.screen.join("\n")
                );
            }
        }
    }
    r.check();
}

/// The air the reply ends with is a ROW of its own, and it is not the marker's: the counts stand in
/// the row UNDER it, at the conversation's own indent, whatever drew last above them.
fn the_marker_under_its_air(screen: &[String], needle: &str, what: &str) -> usize {
    let marker = the_markers_own_row(screen, needle, what);
    assert!(
        marker > 0 && screen[marker - 1].trim().is_empty(),
        "{what}: the marker is glued to the row above it - the reply's air is gone:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        left_edge(&screen[marker]),
        Some(App::GUTTER),
        "{what}: the marker is not at the reply's own indent:\n{}",
        screen.join("\n")
    );
    marker
}

/// The operator's first shape, measured 2026-12-03 on this Mac: a prompt, then a turn that thinks
/// and proposes two calls with NO reply text yet - and `[2 tool calls, 4 thinking lines]` was drawn
/// as the prompt's second line. The air the reply will end with is between them, and the counts have
/// the row under it; the first text landing moves neither the foot nor the counts' row.
#[test]
fn a_marker_under_a_prompt_with_no_reply_keeps_the_replys_air() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply(
        "it thinks",
        testing::reasoning("t1", "check the caller before the callee"),
    );
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    let one = r.apply(
        "c2 proposed",
        testing::proposed_on("t1", "c2", "bash", "cargo test"),
    );
    let marker =
        the_marker_under_its_air(&r.frames[one].screen, "2 tool calls", "under the prompt");
    at_the_foot(&r.frames[one], marker, "under the prompt");
    let status = status_row(&r.frames[one].screen).expect("a composer");
    // The prompt's last line was the row above, and the air is the row the counts took nothing from.
    assert!(
        !r.frames[one].screen[marker - 2].trim().is_empty(),
        "the prompt's last line is not two above the counts:\n{}",
        r.frames[one].screen.join("\n")
    );
    // The first reply text lands, below the counts: the counts keep their place directly over it,
    // and the frame's air above them.
    let typed = r.apply("its first line", text("t1", "I will check the ledger."));
    let screen = &r.frames[typed].screen;
    let marker = the_marker_under_its_air(screen, "2 tool calls", "under the first text");
    at_the_foot(&r.frames[typed], marker, "under the first text");
    let reply = row_with(screen, "I will check the ledger.")
        .unwrap_or_else(|| panic!("{}", screen.join("\n")));
    assert_eq!(
        reply,
        marker + 1,
        "the answer is not the line directly under the counts:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        status_row(screen),
        Some(status),
        "the first reply text moved the status row"
    );
    r.check();
}

/// The operator's second shape: the reply HAS text, and `[1 tool call, 5 thinking lines]` was drawn
/// as the last line of its prose. The counts now stand in their own row ABOVE the answer, with the
/// frame's air above them and the prose streaming directly under them.
#[test]
fn a_marker_under_the_replys_prose_keeps_its_air() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply(
        "it thinks",
        testing::reasoning("t1", "check the caller before the callee"),
    );
    r.apply(
        "its reply",
        text("t1", "Two corrections to my earlier report."),
    );
    let f = r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    let screen = &r.frames[f].screen;
    let marker = the_marker_under_its_air(screen, "1 tool call", "under the prose");
    at_the_foot(&r.frames[f], marker, "under the prose");
    let prose =
        row_with(screen, "Two corrections").unwrap_or_else(|| panic!("{}", screen.join("\n")));
    assert_eq!(
        prose,
        marker + 1,
        "the prose is not the line directly under the counts:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        left_edge(&screen[prose]),
        left_edge(&screen[marker]),
        "the counts are not at the prose's own indent:\n{}",
        screen.join("\n")
    );
    r.check();
}

/// The operator's third shape: the row above the counts was a `[meanwhile]` card's last line, and
/// `[2 tool calls]` was drawn as its second line. A card ends with its own air, and the counts stand
/// in the row under it - so the card's last row is never the line they are drawn on.
#[test]
fn a_marker_under_a_notice_cards_last_row_keeps_its_air() {
    let mut a = super::jobcard::with_notice(super::jobcard::MEANWHILE);
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    let f = r.apply(
        "c2 proposed",
        testing::proposed_on("t1", "c2", "bash", "cargo test"),
    );
    let screen = &r.frames[f].screen;
    let marker = the_marker_under_its_air(screen, "2 tool calls", "under the notice");
    assert_eq!(
        r.frames[f].mark.foot,
        Some(marker),
        "the counts are not the transcript's last row:\n{}",
        screen.join("\n")
    );
    // The card's LAST row is two above the counts: the card's own air is between them.
    let card = screen
        .iter()
        .rposition(|r| r.contains("⎿ ended"))
        .unwrap_or_else(|| panic!("{}", screen.join("\n")));
    assert_eq!(
        marker,
        card + 2,
        "the card's last row and its air are not the two rows above the counts:\n{}",
        screen.join("\n")
    );
    r.check();
}

// A picture the reply's own markdown named. `REPLY_IMAGES` is one map for the whole process keyed
// by `(item, target)`, so the pair is this test's own: two tests naming one row with two pictures
// draw each other's.
const PIC_ITEM: &str = "the-marker-picture-row";
const PIC_TARGET: &str = "the-marker-picture.png";

/// One event and one frame at a size of the test's own choosing: the replay's `W`/`H` are the 100×24
/// the rest of this file measures against, and a defect about a WIDE pane needs a wider one.
fn frame(a: &mut App, w: usize, h: usize, e: SessionEvent) -> Vec<String> {
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(seq + 1, e)));
    a.screen(w, h)
}

/// The rows of a drawing that ARE a picture: a terminal fills them from bytes it holds, and until it
/// does they are one placeholder cell each. Nothing of the head's is ever drawn on one.
fn picture_rows(screen: &[String]) -> Vec<String> {
    screen
        .iter()
        .filter(|l| l.contains('\u{10EEEE}'))
        .cloned()
        .collect()
}

/// The same rows of the HISTORY - the walk's own buffer, not the glass. A full pane scrolls as rows
/// arrive below it, so a picture's GLASS rows move for a reason that is not a defect; what must not
/// move is what the transcript drew, and a marker glued into a picture's row changes this.
fn picture_history(a: &App) -> Vec<String> {
    a.hist_lines
        .iter()
        .filter(|l| l.contains('\u{10EEEE}'))
        .cloned()
        .collect()
}

/// The marker on a pane wide enough that the old layout was unmissable, in the operator's own
/// sequence: a reply with thinking, then the first tool call.
///
/// The counts used to be GLUED to the last line the walk drew, so on a wide pane they sat wherever
/// that line ended - MEASURED 2026-12-03 at 160 columns: column 80, two thirds across, with nothing
/// under them. That is the operator's *floating in the middle of the screen*. The frame keeps a row
/// for them instead (`App::marker_row`), the air the reply ends with, and they start at its own left
/// edge - the same column the reply above them is set at.
#[test]
fn the_run_markers_row_is_the_left_edge_of_its_own_row() {
    let (w, h) = (160, 30);
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.screen(w, h);
    let reply = "I will check the ledger.";
    for e in [
        testing::turn_started("t1"),
        testing::reasoning("t1", "check the caller before the callee"),
        text("t1", reply),
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
        started("t1", "c1", "read"),
        finished("t1", "c1"),
        testing::turn_finished_round("t1"),
        testing::appended("a1", "assistant"),
    ] {
        frame(&mut a, w, h, e);
    }
    // The reply's row LANDS: its words leave the pane and the counts are the walk's own now. This is
    // the frame the old layout glued them to the end of that line.
    let landed = frame(
        &mut a,
        w,
        h,
        SessionEvent::TranscriptContent {
            item_id: "a1".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: reply.into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    );
    let prose = row_with(&landed, reply).expect("the reply's own row");
    let mine = the_markers_own_row(&landed, "tool call", "the counts under a landed reply");
    assert_ne!(
        mine,
        prose,
        "the counts are on the reply's line:\n{}",
        landed.join("\n")
    );
    assert_eq!(
        left_edge(&landed[mine]),
        left_edge(&landed[prose]),
        "the counts are not at the reply's own left edge:\n{}",
        landed.join("\n")
    );
    // And a hidden row landing under them moves neither the counts nor a row above them.
    frame(&mut a, w, h, testing::appended("k1", "reasoning"));
    let after = frame(
        &mut a,
        w,
        h,
        SessionEvent::TranscriptContent {
            item_id: "k1".into(),
            item: Box::new(TranscriptItem::Reasoning {
                text: "check the caller before the callee".into(),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            }),
        },
    );
    let same = the_markers_own_row(&after, "tool call", "the counts after a hidden row landed");
    assert_eq!(
        (same, left_edge(&after[same])),
        (mine, left_edge(&landed[mine])),
        "the counts moved when a hidden row landed:\n{}",
        after.join("\n")
    );
    assert_eq!(
        &after[..same],
        &landed[..mine],
        "a hidden row moved the conversation above the counts:\n{}",
        after.join("\n")
    );
}

/// The same, with a reply whose LAST prose line is long enough to wrap and whose final line is short
/// enough that the old join would have fitted on it: the counts still open a row of their own at the
/// conversation's left edge, and are not on any line of the reply.
#[test]
fn a_run_marker_under_a_reply_whose_last_line_wraps_still_opens_its_own_row() {
    let (w, h) = (160, 30);
    let reply = "The two readings of the row disagree, and only the file settles which one the \
                 daemon took - so I read it, and then I read the caller it names, and then I read \
                 the queue the caller writes to, because none of the three is an answer on its own.\n\
                 And that is that.";
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.screen(w, h);
    for e in [
        testing::turn_started("t1"),
        text("t1", reply),
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
        testing::turn_finished_round("t1"),
        testing::appended("a1", "assistant"),
    ] {
        frame(&mut a, w, h, e);
    }
    let landed = frame(
        &mut a,
        w,
        h,
        SessionEvent::TranscriptContent {
            item_id: "a1".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: reply.into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    );
    // The premise: the reply wrapped, and its last line is short - `And that is that.` - which is
    // exactly the shape a glued marker used to sit at the end of.
    let last = row_with(&landed, "And that is that.").expect("the reply's last line");
    let mine = the_markers_own_row(&landed, "tool call", "the counts under a wrapped reply");
    assert!(
        mine > last,
        "the counts are not under the reply:\n{}",
        landed.join("\n")
    );
    assert_eq!(
        left_edge(&landed[mine]),
        left_edge(&landed[last]),
        "the counts are not at the reply's own left edge:\n{}",
        landed.join("\n")
    );
    assert!(
        !landed[last].contains("tool call"),
        "the counts are glued to the reply's last line:\n{}",
        landed.join("\n")
    );
}

/// A reply that ENDS in a picture, and then a tool call - the operator's second report of the same
/// day, where the counts came off the picture's row and landed on a new line under it the moment a
/// call was proposed. The picture's rows are the conversation's, so they must not move, and the
/// counts take the frame's own air BELOW them, at the left edge - never the picture's own row.
#[test]
fn a_run_marker_under_a_reply_that_ends_in_a_picture_is_on_one_row_and_moves_nothing() {
    let (w, h) = (160, 30);
    let reply = format!("The screenshot is the whole of the answer:\n\n![shot]({PIC_TARGET})");
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    // The one form this head draws: the kitty protocol's placeholders, which are ordinary rows.
    a.set_proto(rano::term::Proto::Kitty);
    a.screen(w, h);
    // The upload pass reads the file and remembers the picture; the renderer only reads the memory,
    // so this test states it - and the box is cut from the shape alone.
    crate::ui::render::remember_reply_image(
        PIC_ITEM,
        PIC_TARGET,
        (0x00_5150, Some(320), Some(200)),
    );
    for e in [
        testing::turn_started("t1"),
        testing::appended(PIC_ITEM, "assistant"),
    ] {
        frame(&mut a, w, h, e);
    }
    let landed = frame(
        &mut a,
        w,
        h,
        SessionEvent::TranscriptContent {
            item_id: PIC_ITEM.into(),
            item: Box::new(TranscriptItem::Assistant {
                text: reply,
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    );
    let picture = picture_rows(&landed);
    assert!(
        picture.len() >= 2,
        "the fixture did not draw a picture:\n{}",
        landed.join("\n")
    );
    let drew = picture_history(&a);
    assert!(
        drew.len() >= 2,
        "the fixture did not draw a picture:\n{}",
        landed.join("\n")
    );
    // A call is proposed under it: the counts arrive, and the picture does not move.
    let marked = frame(
        &mut a,
        w,
        h,
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    assert_eq!(
        picture_history(&a),
        drew,
        "the picture's own rows changed when the counts arrived:\n{}",
        marked.join("\n")
    );
    let mine = the_markers_own_row(&marked, "tool call", "the counts under a picture");
    assert!(
        !marked[mine].contains('\u{10EEEE}'),
        "the counts are drawn on the picture's own row:\n{}",
        marked.join("\n")
    );
    // Under the picture, above the margin: the frame's own air row, which is the row above the
    // margin in every state (`the-margin-above-the-status-line-stays`).
    let status = status_row(&marked).expect("a composer");
    assert_eq!(
        mine + 2,
        status,
        "the counts are not the conversation's last row, two above the status row:\n{}",
        marked.join("\n")
    );
    assert!(
        marked[status - 1].trim().is_empty(),
        "the margin under the counts is gone:\n{}",
        marked.join("\n")
    );
    // And a hidden thought landing under them arms the row the frame keeps for the run that landed
    // (`App::marker_row`): the counts are still one row of their own at the left edge, still the
    // conversation's last line, and the picture's own rows are untouched.
    frame(&mut a, w, h, testing::appended("k-pic", "reasoning"));
    let after = frame(
        &mut a,
        w,
        h,
        SessionEvent::TranscriptContent {
            item_id: "k-pic".into(),
            item: Box::new(TranscriptItem::Reasoning {
                text: "check the caller before the callee".into(),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            }),
        },
    );
    assert_eq!(
        picture_history(&a),
        drew,
        "the picture changed when a hidden row landed:\n{}",
        after.join("\n")
    );
    let same = the_markers_own_row(&after, "tool call", "the counts after a hidden row landed");
    assert_eq!(
        left_edge(&after[same]),
        left_edge(&marked[mine]),
        "the counts moved off the left edge when a hidden row landed:\n{}",
        after.join("\n")
    );
    let status = status_row(&after).expect("a composer");
    assert_eq!(
        same + 2,
        status,
        "the counts are not the conversation's last row after a hidden row landed:\n{}",
        after.join("\n")
    );
}

/// The operator's arangodb turn: a round of hidden work landed, then the next round's reply streamed.
/// The counts are the work BEFORE the reply, so they stand above it while it streams - not at the foot
/// under it, where the reply's row landing lifted them over it and a new count started under it.
#[test]
fn a_landed_runs_count_stays_above_the_reply_that_streams_after_it() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    bare_round(&mut r, 1, "read");
    r.apply("the next round starts", testing::turn_started("t2"));
    let streams = r.apply(
        "the next reply streams",
        text("t2", "The ledger says nine."),
    );
    let screen = &r.frames[streams].screen;
    let marker = row_with(screen, "1 tool call")
        .unwrap_or_else(|| panic!("no count:\n{}", screen.join("\n")));
    let prose =
        row_with(screen, "The ledger says").unwrap_or_else(|| panic!("{}", screen.join("\n")));
    assert!(
        marker < prose,
        "the earlier round's count is drawn under the reply that came after it:\n{}",
        screen.join("\n")
    );
    r.apply(
        "the reply's row is announced",
        testing::appended("a2", "assistant"),
    );
    let landed = r.apply(
        "the reply's row lands",
        SessionEvent::TranscriptContent {
            item_id: "a2".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "The ledger says nine.".into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    );
    let screen = &r.frames[landed].screen;
    let marker = row_with(screen, "1 tool call")
        .unwrap_or_else(|| panic!("no count:\n{}", screen.join("\n")));
    let prose =
        row_with(screen, "The ledger says").unwrap_or_else(|| panic!("{}", screen.join("\n")));
    assert!(marker < prose, "{}", screen.join("\n"));
}

/// The operator's next prompt, sent from this head: the last turn ended on hidden work, and until the
/// reply started the new turn's thinking advanced the OLD turn's count above the prompt, then moved
/// into a count under it.
#[test]
fn a_new_turns_thinking_is_not_counted_above_its_prompt() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    bare_round(&mut r, 1, "read");
    r.apply("the turn ends", testing::turn_ended("t1"));
    typed(&mut r.app, "now the second question");
    let _ = r.app.key(Key::Enter);
    r.apply("the next turn starts", testing::turn_started("t2"));
    let thinks = r.apply("it thinks", testing::reasoning("t2", "one\ntwo\nthree"));
    let check = |screen: &[String]| {
        let prompt = row_with(screen, "now the second question")
            .unwrap_or_else(|| panic!("no prompt:\n{}", screen.join("\n")));
        let old = row_with(screen, "1 tool call")
            .unwrap_or_else(|| panic!("no old count:\n{}", screen.join("\n")));
        assert!(
            old < prompt && !screen[old].contains("thinking"),
            "the new turn's thinking is counted in the old turn's block:\n{}",
            screen.join("\n")
        );
    };
    check(&r.frames[thinks].screen);
    r.apply("the prompt is announced", testing::appended("u2", "user"));
    let f = r.apply("it thinks more", testing::reasoning("t2", "\nfour"));
    check(&r.frames[f].screen);
    r.apply(
        "the prompt lands",
        testing::content("u2", "now the second question"),
    );
    let f = r.apply("it thinks again", testing::reasoning("t2", "\nfive"));
    check(&r.frames[f].screen);
}

/// The operator's steer: a prompt queued mid-turn waits for the step boundary, so the work still in
/// flight is the run's own and its count keeps moving above the echo instead of freezing.
#[test]
fn a_steer_queued_mid_turn_does_not_freeze_the_runs_count() {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut r = Replay::new(a);
    r.apply("the turn starts", testing::turn_started("t1"));
    r.apply("it thinks", testing::reasoning("t1", "one\ntwo"));
    r.apply(
        "c1 proposed",
        testing::proposed_on("t1", "c1", "read", "/etc/hosts"),
    );
    r.apply("c1 starts", started("t1", "c1", "read"));
    result_row(&mut r, "c1's row lands", "r1");
    typed(&mut r.app, "and check the other file too");
    let _ = r.app.key(Key::Enter);
    let before = r.apply(
        "it thinks again",
        testing::reasoning("t1", "three\nfour\nfive"),
    );
    let after = r.apply(
        "and more",
        testing::reasoning("t1", "\nsix\nseven\neight\nnine"),
    );
    let count = |f: usize| {
        let screen = &r.frames[f].screen;
        let echo = row_with(screen, "and check the other file")
            .unwrap_or_else(|| panic!("no echo:\n{}", screen.join("\n")));
        let at = row_with(screen, "tool call")
            .unwrap_or_else(|| panic!("no count:\n{}", screen.join("\n")));
        assert!(
            at < echo,
            "the run's count is under the steer:\n{}",
            screen.join("\n")
        );
        screen[at].trim().to_string()
    };
    let (b, a) = (count(before), count(after));
    assert_ne!(b, a, "the run's count froze while the turn kept thinking");
}
