//! Transient statuses ride the reserved status row, and the conversation never moves for them:
//! every test renders before, during and after, and asserts that every row above the status row
//! is byte-identical in all three while the transient's words sit on that row itself.

use super::*;

const W: usize = 100;
const H: usize = 24;

/// The three frames agree above the status row, and `needle` is on the status row itself.
/// Found in `during` by its words; `before` and `after` must not carry them there and must be the
/// same height, so the row is the same reserved line in all three and nothing above it moved.
fn still(before: &[String], during: &[String], after: &[String], needle: &str) -> usize {
    assert_eq!(before.len(), during.len(), "the frame changed height");
    assert_eq!(during.len(), after.len(), "the frame changed height");
    let at = during
        .iter()
        .position(|r| r.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is not on the screen:\n{}", during.join("\n")));
    assert!(
        !before[at].contains(needle) && !after[at].contains(needle),
        "{needle:?} was there before or stayed after:\n{}\n---\n{}",
        before.join("\n"),
        after.join("\n")
    );
    for (name, other) in [("before", before), ("after", after)] {
        assert_eq!(
            &other[..at],
            &during[..at],
            "the rows above the status row moved ({name} vs during):\n{}\n---\n{}",
            other.join("\n"),
            during.join("\n")
        );
    }
    // It is the status row - the line directly above the composer's box, not a row of its
    // own somewhere else.
    assert!(
        during[at + 1].trim_start().starts_with('╭'),
        "{needle:?} is not on the row above the box:\n{}",
        during.join("\n")
    );
    at
}

/// A conversation with enough in it to fill the body, attached and idle.
fn conversation(busy: bool) -> (App, std::sync::Arc<Hub>) {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t0"));
    for i in 0..30 {
        hub.publish(testing::delta("t0", &format!("line {i} of the answer\n\n")));
    }
    hub.publish(testing::turn_finished("t0"));
    if busy {
        hub.publish(testing::turn_started("t1"));
        hub.publish(testing::delta("t1", "working on it"));
    }
    let mut a = app();
    a.clock(1_000);
    a.apply(hello("s", vec![brief("s", "one", busy)], hub.snapshot()));
    a.screen(W, H);
    (a, hub)
}

fn accepted(a: &App, note: &str) -> ServerFrame {
    ServerFrame::Accepted {
        client_request_id: "r".into(),
        seq: a.seq,
        note: note.into(),
    }
}

fn boot(code: &str, detail: &str) -> SessionEvent {
    SessionEvent::Warning {
        code: code.into(),
        detail: detail.into(),
        compaction: None,
    }
}

/// Each transient, on and off, idle and mid-turn: resync, a job-output read acknowledged, the
/// link dropping for a moment, and the daemon's boot step.
#[test]
fn transients_are_drawn_in_the_status_row_and_the_conversation_never_moves() {
    for busy in [false, true] {
        // resync - the violet line the operator saw.
        let (mut a, hub) = conversation(busy);
        let before = a.screen(W, H);
        a.apply(ServerFrame::Resync {
            reason: "queue overflow".into(),
            dropped: 0,
            snapshot: Box::new(hub.snapshot()),
            scrubbed: Default::default(),
        });
        let during = a.screen(W, H);
        a.clock(1_000 + NOTICE_MS + 1);
        let after = a.screen(W, H);
        let at = still(&before, &during, &after, "resync: queue overflow");
        if busy {
            assert!(during[at].contains("Responding"), "{}", during[at]);
            let (turn, notice) = (
                during[at].find("Responding").unwrap(),
                during[at].find("resync").unwrap(),
            );
            assert!(
                turn < notice,
                "the turn's clock comes first: {}",
                during[at]
            );
        }

        // "reading output of job …" - the acknowledgement an older daemon sends for every
        // read, and so for every one-second refresh of the jobs pane.
        let (mut a, _hub) = conversation(busy);
        let before = a.screen(W, H);
        let f = accepted(&a, "reading output of job j7");
        a.apply(f);
        let during = a.screen(W, H);
        a.clock(1_000 + NOTICE_MS + 1);
        let after = a.screen(W, H);
        let at = still(&before, &during, &after, "reading output of job j7");
        assert_eq!(busy, during[at].contains("Responding"), "{}", during[at]);

        // The link down for a moment - a daemon restart, under the impatient threshold.
        let (mut a, _hub) = conversation(busy);
        let before = a.screen(W, H);
        a.link_down("the daemon closed the connection");
        let during = a.screen(W, H);
        // Up again. (The `Hello` that does this in life also files the "daemon is back" note in
        // the conversation - a row of history, at the point it happened, not a transient.)
        a.link = Link::Attached;
        let after = a.screen(W, H);
        still(&before, &during, &after, "reconnecting");

        // The daemon's boot step, which is not a row at the foot of the body.
        let (mut a, _hub) = conversation(busy);
        let before = a.screen(W, H);
        let seq = a.seq;
        a.apply(ServerFrame::Event(env(
            seq + 1,
            boot("daemon_starting", "starting: loading the vocabulary"),
        )));
        let during = a.screen(W, H);
        a.apply(ServerFrame::Event(env(
            seq + 2,
            boot("daemon_started", "started: the daemon takes prompts now"),
        )));
        let after = a.screen(W, H);
        still(
            &before,
            &during,
            &after,
            "daemon starting: loading the vocabulary",
        );
    }
}

/// Mid-turn, a transient is the first thing the row gives up - the turn's own words are never
/// cut for it, and a notice cut to the room it has ends in the click hint and is a target.
#[test]
fn a_narrow_status_row_drops_the_transient_before_the_turn() {
    let (mut a, _hub) = conversation(true);
    let f = accepted(
        &a,
        "reading output of job j7 — a long acknowledgement that cannot fit",
    );
    a.apply(f);
    // Room for the turn and a cut notice.
    let (row, cut) = a.status_row(90);
    assert!(row.contains("Responding"), "{row}");
    assert!(cut.is_some(), "the notice was not cut: {row}");
    assert!(
        row.contains(crate::ui::transcript::line_cards::CLICK),
        "{row}"
    );
    assert!(visible_width(&row) <= 90, "{row}");
    // No room for any of it: the notice goes, the turn stays whole.
    let (row, cut) = a.status_row(50);
    assert!(row.contains("Responding"), "{row}");
    assert!(!row.contains("reading"), "{row}");
    assert!(cut.is_none());
}

/// The jobs pane's read and its one-second refresh: with the output window on screen, each
/// re-read the older daemon acknowledges says `reading output of job …` - in the status row, and
/// the window above it does not move.
#[test]
fn the_job_output_refresh_never_moves_the_pane() {
    let window = |lines: Vec<&str>, to: u64| SessionEvent::JobOutput {
        job: "j16496".into(),
        from: 0,
        to,
        produced: to,
        dropped: 0,
        state: "running".into(),
        never_ran: false,
        lines: lines.into_iter().map(String::from).collect(),
        next: None,
    };
    let mut a = App::new(plain_cfg(W));
    a.session_id = "s1".into();
    a.clock(10_000);
    a.apply(jobs_frame(
        "s1",
        vec![daemon_job("j16496", "docker pull serenedb", true)],
    ));
    a.key(Key::CtrlQ);
    assert!(matches!(
        a.key(Key::Enter),
        Some(Action::ReadJobOutput { .. })
    ));
    // The first read: acknowledged (an older daemon), then answered.
    let f = accepted(&a, "reading output of job j16496");
    a.apply(f);
    let reading = a.screen(W, H);
    assert!(
        reading
            .iter()
            .any(|r| r.contains("reading output of job j16496")),
        "{}",
        reading.join("\n")
    );
    a.apply(ServerFrame::Event(env(1, window(vec!["Pulling"], 7))));
    a.clock(12_000);
    let before = a.screen(W, H);
    // The refresh: the clock asks again, the daemon acknowledges, the window lands unchanged.
    a.clock(13_000);
    assert!(
        a.take_actions()
            .iter()
            .any(|x| matches!(x, Action::ReadJobOutput { .. })),
        "no refresh was asked for"
    );
    let f = accepted(&a, "reading output of job j16496");
    a.apply(f);
    let during = a.screen(W, H);
    a.apply(ServerFrame::Event(env(2, window(vec!["Pulling"], 7))));
    a.clock(13_000 + NOTICE_MS + 1);
    let after = a.screen(W, H);
    still(&before, &during, &after, "reading output of job j16496");
}

// The long waits: the fill, fold and announced-rows progress, drawn as one line in the status
// row so the foot of the conversation never appears, changes height or empties as an operation
// starts, moves from reading to writing, or ends.

/// [`conversation`], with a turn this head watched start - so mid-turn the row reads
/// `Responding · 4.0s` rather than the snapshot's long `started before this head attached`, and
/// what is measured is the progress after it rather than a row the turn already filled.
fn watched(busy: bool) -> (App, std::sync::Arc<Hub>) {
    let (mut a, hub) = conversation(busy);
    if let Some(t) = a.turn.as_mut() {
        t.started_ms = 1_000;
    }
    a.screen(W, H);
    (a, hub)
}

fn filling(what: &str, done: u64, total: u64) -> SessionEvent {
    SessionEvent::Filling {
        what: what.into(),
        unit: "rows".into(),
        done,
        total,
    }
}

/// One server prefill frame of a 66,000-token half, `processed` tokens read. No clock: one
/// frame with none says no rate, which the row forms are tested without.
fn server_frame(processed: u64) -> letibot_sessionlog::event::PromptProgress {
    server_frame_of(66_000, processed)
}

/// A server prefill frame of a `total`-token half, `processed` read and no clock.
fn server_frame_of(total: u64, processed: u64) -> letibot_sessionlog::event::PromptProgress {
    letibot_sessionlog::event::PromptProgress {
        total,
        cache: 0,
        processed,
        time_ms: 0,
        estimated: false,
    }
}

/// A frame the DAEMON guessed: a self-hosted door that answers neither `return_progress` nor a
/// progress endpoint, advancing at the speed this door has shown.
fn estimated_frame(total: u64, cache: u64, processed: u64, time_ms: u64) -> SessionEvent {
    SessionEvent::PromptProgress {
        turn_id: "t1".into(),
        progress: letibot_sessionlog::event::PromptProgress {
            total,
            cache,
            processed,
            time_ms,
            estimated: true,
        },
    }
}

/// A half of a 66,000-token prompt (the server's count), reading `processed` or `written`.
fn folding(processed: u64, written: u64) -> SessionEvent {
    folding_of(66_000, processed, written)
}

/// The same frame with the half's own prompt named: the prompt is the box's ledger count and the
/// frame is the server's, and they are not the same number.
fn folding_of(prompt_tokens: u64, processed: u64, written: u64) -> SessionEvent {
    fold_frame(
        prompt_tokens,
        processed,
        written,
        Some(server_frame(processed)),
    )
}

/// The frame is the caller's, and `processed` is as the wire carries it: the last frame's count,
/// or a daemon's own where it sends no frame at all.
fn fold_frame(
    prompt_tokens: u64,
    processed: u64,
    written: u64,
    progress: Option<letibot_sessionlog::event::PromptProgress>,
) -> SessionEvent {
    fold_frame_sized(prompt_tokens, processed, written, progress, None)
}

/// ... and the same frame with the MODEL's count of the half's prompt on it, as the daemon sends it:
/// `Some(Reported)` once the round's usage arrived, `Some(Estimated)` while it is still reading,
/// `None` from a session that measured no pair and got no usage.
fn fold_frame_sized(
    prompt_tokens: u64,
    processed: u64,
    written: u64,
    progress: Option<letibot_sessionlog::event::PromptProgress>,
    model_prompt: Option<letibot_sessionlog::event::PromptSize>,
) -> SessionEvent {
    SessionEvent::CompactionProgress {
        half: 1,
        halves: 2,
        prompt_tokens,
        processed,
        written,
        unit: "tokens".into(),
        tail: String::new(),
        progress,
        model_prompt,
    }
}

/// Every frame in `frames` has the same height and the same rows above the status row, and the
/// status row is the row directly above the composer's box. Returns that row's index.
fn body_still(frames: &[(&str, &Vec<String>)]) -> usize {
    let (first_name, first) = frames[0];
    let at = first
        .iter()
        .position(|r| r.trim_start().starts_with('╭'))
        .expect("the composer's box")
        - 1;
    for (name, f) in frames {
        assert_eq!(f.len(), first.len(), "the frame changed height ({name})");
        assert!(
            f[at + 1].trim_start().starts_with('╭'),
            "the box moved ({name}):\n{}",
            f.join("\n")
        );
        assert_eq!(
            &f[..at],
            &first[..at],
            "the rows above the status row moved ({first_name} vs {name}):\n{}\n---\n{}",
            first.join("\n"),
            f.join("\n")
        );
    }
    at
}

/// Each progress kind, before / start / mid / end, idle and mid-turn: nothing above the status
/// row moves, and the status row carries the one-line form - label, bar, numbers.
#[test]
fn every_progress_rides_the_status_row_and_the_conversation_never_moves() {
    for busy in [false, true] {
        // A fill the daemon named - a restore, an import, a compaction's carry.
        let (mut a, _hub) = watched(busy);
        let before = a.screen(W, H);
        let seq = a.seq;
        a.apply(ServerFrame::Event(env(
            seq + 1,
            filling("restoring the stored conversation", 0, 2_000),
        )));
        let start = a.screen(W, H);
        a.clock(5_000);
        a.apply(ServerFrame::Event(env(
            seq + 2,
            filling("restoring the stored conversation", 1_000, 2_000),
        )));
        let mid = a.screen(W, H);
        a.apply(ServerFrame::Event(env(
            seq + 3,
            filling("restoring the stored conversation", 2_000, 2_000),
        )));
        let end = a.screen(W, H);
        let at = body_still(&[
            ("before", &before),
            ("start", &start),
            ("mid", &mid),
            ("end", &end),
        ]);
        assert!(
            start[at].contains("Restoring the stored conversation · ▐"),
            "{}",
            start[at]
        );
        assert!(start[at].contains("   0/2000 rows"), "{}", start[at]);
        assert!(mid[at].contains(" 50%"), "{}", mid[at]);
        assert!(mid[at].contains("1000/2000 rows"), "{}", mid[at]);
        assert!(mid[at].contains("4.0s"), "the clock runs: {}", mid[at]);
        assert!(!end[at].contains("Restoring"), "{}", end[at]);
        assert!(!before[at].contains("Restoring"), "{}", before[at]);
        assert_eq!(busy, mid[at].contains("Responding"), "{}", mid[at]);
        if busy {
            assert!(
                mid[at].find("Responding").unwrap() < mid[at].find("Restoring").unwrap(),
                "the turn's words come first: {}",
                mid[at]
            );
        }

        // A reseat's carry: the render onto the new prompt ticks its own bar, then
        // the write has its own from zero - two operations, each its own label and clock, and
        // still nothing above the row moves.
        let (mut a, _hub) = watched(busy);
        let before = a.screen(W, H);
        let seq = a.seq;
        let render = "re-seating: rendering the conversation onto the new prompt";
        let write = "re-seating: writing the carried conversation";
        a.apply(ServerFrame::Event(env(seq + 1, filling(render, 0, 600))));
        let start = a.screen(W, H);
        a.clock(3_000);
        a.apply(ServerFrame::Event(env(seq + 2, filling(render, 320, 600))));
        let mid = a.screen(W, H);
        a.apply(ServerFrame::Event(env(seq + 3, filling(write, 0, 600))));
        let writing = a.screen(W, H);
        a.apply(ServerFrame::Event(env(seq + 4, filling(write, 600, 600))));
        let end = a.screen(W, H);
        let at = body_still(&[
            ("before", &before),
            ("start", &start),
            ("mid", &mid),
            ("writing", &writing),
            ("end", &end),
        ]);
        assert!(start[at].contains("Re-seating: rendering"), "{}", start[at]);
        // Idle the whole form fits; mid-turn, after the turn's words, the daemon's long label
        // keeps its place and the numbers are what give way.
        assert_eq!(!busy, mid[at].contains("320/600"), "{}", mid[at]);
        assert!(
            writing[at].contains("Re-seating: writing"),
            "{}",
            writing[at]
        );
        assert!(!end[at].contains("Re-seating"), "{}", end[at]);
        // The write is its own operation: its clock starts at its own first tick.
        assert_eq!(a.filling_since, 3_000);

        // A fold: reading its half (a bar), then writing (a count), then landing.
        let (mut a, _hub) = watched(busy);
        let before = a.screen(W, H);
        let seq = a.seq;
        a.apply(ServerFrame::Event(env(seq + 1, folding(6_600, 0))));
        let start = a.screen(W, H);
        a.clock(73_000);
        a.apply(ServerFrame::Event(env(seq + 2, folding(41_200, 0))));
        let mid = a.screen(W, H);
        a.apply(ServerFrame::Event(env(seq + 3, folding(66_000, 2_400))));
        let writing = a.screen(W, H);
        // The fold's end is the daemon's durable `compacted` warning, which also files its own
        // row of history; what is under test is the progress line, so it is ended the way that
        // arm ends it and nothing else is added.
        a.compacting = None;
        let end = a.screen(W, H);
        let at = body_still(&[
            ("before", &before),
            ("start", &start),
            ("mid", &mid),
            ("writing", &writing),
            ("end", &end),
        ]);
        assert!(
            start[at].contains("Compacting half 1 of 2 · ▐"),
            "{}",
            start[at]
        );
        assert!(start[at].contains(" 10%"), "{}", start[at]);
        assert!(mid[at].contains("41.2k/66.0k tok read"), "{}", mid[at]);
        assert!(mid[at].contains("1m12s"), "the clock runs: {}", mid[at]);
        assert!(
            writing[at].contains("Compacting half 1 of 2 · 66.0k tok prompt · 2400 tokens written"),
            "writing is a count, not a bar, and the prompt it read keeps its place: {}",
            writing[at]
        );
        assert!(!writing[at].contains('▐'), "{}", writing[at]);
        assert!(!end[at].contains("Compacting"), "{}", end[at]);

        // A snapshot's announced rows: the snapshot itself replaces the conversation, and
        // every body that lands is a row - so what is asserted is that the LINE costs no row:
        // arriving, then past the patience the finding, then cleared, all on one body.
        let mut a = app();
        a.clock(1_000);
        a.apply(snapshot_hello("snap", 6));
        let arriving = a.screen(W, H);
        a.clock(1_000 + BODY_PATIENCE + 1);
        let stalled = a.screen(W, H);
        a.bulk = None;
        let cleared = a.screen(W, H);
        let at = body_still(&[
            ("arriving", &arriving),
            ("stalled", &stalled),
            ("cleared", &cleared),
        ]);
        assert!(
            arriving[at].contains("Rows arriving · ▐"),
            "{}",
            arriving[at]
        );
        assert!(arriving[at].contains("0/6 rows"), "{}", arriving[at]);
        assert!(
            stalled[at].contains("6 row(s) never filled · snap.0, snap.1, snap.2, … (3 more)"),
            "{}",
            stalled[at]
        );
        assert!(!cleared[at].contains("never filled"), "{}", cleared[at]);
    }
}

/// The bar is the SERVER's, frame against frame: `processed` is a fraction of the frame's
/// `total`, both in the server's tokens, whatever the ledger's `prompt_tokens` says. On a box
/// whose ledger counts another tokenizer the two are 3.4x apart, and either way round the ledger
/// count was the denominator: a bar that never filled, or one that never drew.
#[test]
fn the_folds_bar_divides_the_servers_count_by_the_servers_total() {
    for (ledger, way) in [(19_412u64, "smaller"), (224_400, "larger")] {
        let (mut a, _hub) = conversation(false);
        let seq = a.seq;
        a.apply(ServerFrame::Event(env(
            seq + 1,
            fold_frame(ledger, 41_200, 0, Some(server_frame(41_200))),
        )));
        let (row, _) = a.status_row(120);
        assert!(
            row.contains("Compacting half 1 of 2 · ▐"),
            "ledger {way}: {row}"
        );
        assert!(row.contains(" 62%"), "41.2k of the server's 66.0k: {row}");
        assert!(row.contains("41.2k/66.0k tok read"), "ledger {way}: {row}");
        assert!(
            !row.contains(&progress::thousands(ledger)),
            "the ledger count is nowhere on the row ({way}): {row}"
        );
    }
}

/// The SIZE on the row is the MODEL's count of the fold's prompt, and the ledger's figure never
/// rides it as a `tok`. On the door this was found on the two counts are 3.2x apart, and the row
/// said `727,552 tok prompt` for a fold the model was sent 228,000 of. Where the round has not
/// reported, the daemon scales the ledger by the pair the session measured and says it is an
/// estimate; once it reports, the row says the provider's own number — and the write counter keeps
/// its place, because the usage arrives where the writing starts.
#[test]
fn a_fold_says_the_models_size_and_never_the_ledgers_as_tok() {
    use letibot_sessionlog::event::PromptSize;
    // What the box counts for this half's prompt, and what the model was sent.
    let ledger = 727_552u64;
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    // A messages transport: no prefill frame at all, a measured session, and a round still reading.
    a.apply(ServerFrame::Event(env(
        seq + 1,
        fold_frame_sized(ledger, 0, 0, None, Some(PromptSize::Estimated(228_000))),
    )));
    let (row, _) = a.status_row(120);
    assert!(
        row.contains(&format!("~{} tok prompt", progress::thousands(228_000))),
        "the estimate, and marked as one: {row}"
    );
    assert!(
        !row.contains(&progress::thousands(ledger)),
        "the ledger's count is nowhere on the row: {row}"
    );
    assert!(
        !row.contains('▐') && !row.contains('%'),
        "no bar and no percentage without a server total: {row}"
    );

    // The round ends and the provider says what it was sent. The estimate is gone, the `~` with it,
    // and the half's writing is still said: this is the moment the operator's row had nothing for.
    a.apply(ServerFrame::Event(env(
        seq + 2,
        fold_frame_sized(ledger, 0, 1_200, None, Some(PromptSize::Reported(235_581))),
    )));
    let (row, _) = a.status_row(120);
    assert!(
        row.contains(&format!("{} tok prompt", progress::thousands(235_581))),
        "the provider's own count of the prompt: {row}"
    );
    assert!(!row.contains("~2"), "no longer an estimate: {row}");
    assert!(
        row.contains("1200 tokens written"),
        "and what the half has written: {row}"
    );
    assert!(
        !row.contains(&progress::thousands(ledger)),
        "still no ledger count anywhere: {row}"
    );

    // A session no round has measured and no provider has answered: there is no MODEL-side number,
    // so the ledger's count rides the row with its own unit named rather than the model's.
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(
        seq + 1,
        fold_frame(ledger, 0, 0, None),
    )));
    let (row, _) = a.status_row(120);
    assert!(
        row.contains(&format!("{} ledger units", progress::thousands(ledger))),
        "the ledger's count, in the unit it is in: {row}"
    );
    assert!(
        !row.contains("tok"),
        "and the model's word is not spent on it: {row}"
    );
}

/// The rate is the window's, read off the frames' own clock as the turn's prefill bar reads it,
/// and a half opens its own window: the half before it is not a sample of it.
#[test]
fn the_folds_row_says_the_rate_of_its_own_frames() {
    let frame = |half: u64, processed: u64, time_ms: u64| SessionEvent::CompactionProgress {
        half,
        halves: 2,
        prompt_tokens: 22_000,
        processed,
        written: 0,
        unit: "tokens".into(),
        tail: String::new(),
        progress: Some(letibot_sessionlog::event::PromptProgress {
            total: 66_000,
            cache: 0,
            processed,
            time_ms,
            estimated: false,
        }),
        model_prompt: None,
    };
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(seq + 1, frame(1, 1_000, 1_000))));
    a.apply(ServerFrame::Event(env(seq + 2, frame(1, 2_000, 2_000))));
    let (row, _) = a.status_row(120);
    assert!(
        row.contains("1000 tok/s"),
        "half 1, on its own two frames: {row}"
    );
    a.apply(ServerFrame::Event(env(seq + 3, frame(2, 2_000, 1_000))));
    a.apply(ServerFrame::Event(env(seq + 4, frame(2, 4_000, 2_000))));
    let (row, _) = a.status_row(120);
    assert!(row.contains("Compacting half 2 of 2"), "{row}");
    assert!(
        row.contains("2000 tok/s"),
        "half 2's own rate, not the 3000 of both halves' frames: {row}"
    );
}

/// A transport that reports no prefill, or a daemon older than the frame, names no total: no bar,
/// because a server count over a ledger count is the fraction that was wrong. And with no MODEL-side
/// size either — no measured pair, no usage — the row says the ledger's count with that unit named:
/// `tok` belongs to the other count, and on a door with another tokenizer the two are 3x apart.
#[test]
fn a_fold_the_server_named_no_total_for_says_the_ledger_count_and_draws_no_bar() {
    for processed in [0, 41_200] {
        let (mut a, _hub) = conversation(false);
        let seq = a.seq;
        a.apply(ServerFrame::Event(env(
            seq + 1,
            fold_frame(66_000, processed, 0, None),
        )));
        let (row, _) = a.status_row(120);
        assert!(
            row.contains("Compacting half 1 of 2 · 66.0k ledger units"),
            "processed {processed}: {row}"
        );
        assert!(
            !row.contains('▐') && !row.contains('%'),
            "no fraction of unlike counts: {row}"
        );
        assert!(
            !row.contains("tok"),
            "and no `tok` on a ledger count: {row}"
        );
        // Writing is a count of its own, and where no MODEL-side size is known the ledger's figure
        // is not shown as a `tok`: it simply has no size to name.
        a.apply(ServerFrame::Event(env(
            seq + 2,
            fold_frame(66_000, processed, 2_400, None),
        )));
        let (row, _) = a.status_row(120);
        assert!(row.contains("2400 tokens written"), "{row}");
        assert!(
            !row.contains("tok prompt") && !row.contains("tok)"),
            "no `tok` on a ledger count: {row}"
        );
    }
}

/// A fold of a history longer than two windows runs more passes than there were halves, and the
/// row says the plan's own count: `half i of n`, whatever n is. Nothing in the head assumes two.
#[test]
fn the_folds_row_says_the_plans_own_count_when_the_fold_has_more_passes() {
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    let frame = SessionEvent::CompactionProgress {
        half: 3,
        halves: 7,
        prompt_tokens: 241_000,
        processed: 120_000,
        written: 0,
        unit: "tokens".into(),
        tail: String::new(),
        progress: Some(letibot_sessionlog::event::PromptProgress {
            total: 241_000,
            cache: 0,
            processed: 120_000,
            time_ms: 1_000,
            estimated: false,
        }),
        model_prompt: None,
    };
    a.apply(ServerFrame::Event(env(seq + 1, frame)));
    let (row, _) = a.status_row(120);
    assert!(
        row.contains("Compacting half 3 of 7"),
        "the plan's count, drawn as it is: {row}"
    );
    let title = a
        .summary
        .as_ref()
        .map(|v| v.title())
        .expect("the frame opens the summary view");
    assert!(
        title.contains("half 3 of 7"),
        "and the popup's own title says the same: {title}"
    );
}

/// The server's last frame says the prompt is read - `processed == total` - and the bar goes down
/// with it, as the turn's own prefill bar does, until the first token is written.
#[test]
fn the_folds_bar_goes_down_when_the_server_says_the_prompt_is_read() {
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(
        seq + 1,
        fold_frame(19_412, 66_000, 0, Some(server_frame(66_000))),
    )));
    let (row, _) = a.status_row(120);
    assert!(
        !row.contains('▐') && !row.contains("tok read"),
        "read whole, on the server's count: {row}"
    );
}

/// A narrow row gives up the numbers, then the bar - never the label. Idle, at every width
/// from wide to tiny; and mid-turn the turn's own words are never cut for the progress.
#[test]
fn a_narrow_status_row_drops_the_numbers_then_the_bar_and_keeps_the_label() {
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(seq + 1, folding(41_200, 0))));
    a.clock(73_000);
    let label = "Compacting half 1 of 2";
    let mut seen_bar_without_counts = false;
    let mut seen_label_alone = false;
    for w in (24..=120).rev() {
        let (row, click) = a.status_row(w);
        assert!(visible_width(&row) <= w, "{w}: {row}");
        assert!(
            row.contains(label),
            "the label is never dropped ({w}): {row}"
        );
        let (bar, counts, clock) = (
            row.contains('▐'),
            row.contains("tok read"),
            row.contains("1m12s"),
        );
        // The order things go in: the clock, the counts, the bar.
        assert!(
            !clock || counts,
            "the clock outlived the counts ({w}): {row}"
        );
        assert!(!counts || bar, "the counts outlived the bar ({w}): {row}");
        seen_bar_without_counts |= bar && !counts;
        seen_label_alone |= !bar;
        // The detail is a click away - the fold's block said more than any row holds.
        let (title, text) = click.expect("a fold's row is a click target");
        assert_eq!(title, "progress");
        assert!(
            text.contains("conversation is kept either way"),
            "{w}: {text}"
        );
    }
    assert!(seen_bar_without_counts && seen_label_alone);
    // Too narrow for the whole label: cut, still the label's words.
    let (row, _) = a.status_row(16);
    assert!(row.contains("Compacting"), "{row}");

    // Mid-turn the fold IS the turn's work: the row names the fold, never `Responding` beside it.
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(seq + 1, folding(41_200, 0))));
    for w in [100, 60, 40, 30] {
        let (row, _) = a.status_row(w);
        assert!(visible_width(&row) <= w, "{w}: {row}");
        assert!(!row.contains("Responding"), "{w}: {row}");
        assert!(row.contains("Compacting"), "{w}: {row}");
    }
    let (row, _) = a.status_row(100);
    assert!(row.contains("Compacting half 1 of 2 · ▐"), "{row}");
}

/// Two at once: the one that started last, and `+1`. A fold carries its conversation onto the
/// new prompt - a fill - while the fold's own line is still up; the row shows the newer, counts
/// the other, and the click opens both.
#[test]
fn two_progresses_show_the_one_that_started_last_and_count_the_other() {
    let (mut a, _hub) = conversation(false);
    let before = a.screen(W, H);
    let seq = a.seq;
    a.clock(2_000);
    a.apply(ServerFrame::Event(env(seq + 1, folding(41_200, 0))));
    a.clock(3_000);
    a.apply(ServerFrame::Event(env(
        seq + 2,
        filling("compacting: rendering the new transcript", 300, 600),
    )));
    let both = a.screen(W, H);
    let at = body_still(&[("before", &before), ("both", &both)]);
    assert!(
        both[at].contains("Compacting: rendering the new transcript +1 · ▐"),
        "{}",
        both[at]
    );
    assert!(!both[at].contains("half 1 of 2"), "{}", both[at]);
    // The click opens every one that is live, the newest first.
    let (title, text) = a
        .status_click
        .clone()
        .expect("two progresses: the row clicks");
    assert_eq!(title, "progress");
    let (fill, fold) = (
        text.find("compacting: rendering the new transcript")
            .unwrap(),
        text.find("compacting half 1 of 2").unwrap(),
    );
    assert!(fill < fold, "{text}");
    a.key(Key::Click {
        x: 10,
        y: at as u16,
    });
    let popup = super::redcard::popup_text(&mut a);
    assert!(
        super::redcard::holds(&popup, "the conversation is kept either way"),
        "{popup}"
    );

    // The newer ends: the older is the row again, with no count.
    a.key(Key::Esc);
    a.apply(ServerFrame::Event(env(
        seq + 3,
        filling("compacting: rendering the new transcript", 600, 600),
    )));
    let one = a.screen(W, H);
    body_still(&[("before", &before), ("one", &one)]);
    assert!(
        one[at].contains("Compacting half 1 of 2 · ▐"),
        "{}",
        one[at]
    );
    assert!(!one[at].contains("+1"), "{}", one[at]);
}

/// A notice while a progress is up: the progress gives up its numbers to keep the notice
/// whole, keeps its label, and gets the numbers back when the notice goes.
#[test]
fn a_notice_over_a_progress_takes_its_numbers_not_its_label() {
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(
        seq + 1,
        filling("restoring the stored conversation", 1_000, 2_000),
    )));
    let quiet = a.screen(W, H);
    let f = accepted(&a, "reading output of job j7 and a few more words of it");
    a.apply(f);
    let noisy = a.screen(W, H);
    let at = body_still(&[("quiet", &quiet), ("noisy", &noisy)]);
    assert!(quiet[at].contains("1000/2000 rows"), "{}", quiet[at]);
    assert!(
        noisy[at].contains("Restoring the stored conversation"),
        "{}",
        noisy[at]
    );
    assert!(
        noisy[at].contains("reading output of job j7 and a few more words of it"),
        "the notice is whole: {}",
        noisy[at]
    );
    a.clock(1_000 + NOTICE_MS + 1);
    let after = a.screen(W, H);
    assert!(after[at].contains("1000/2000 rows"), "{}", after[at]);
}

/// A switch the daemon has taken and not yet applied is the status row's, and it goes when the
/// switch lands: the `/models` reply saying so scrolls away inside the turn it is about, and the
/// header keeps naming the old model. The needle is the middle, as the row is trimmed to the frame.
#[test]
fn a_switch_waiting_for_the_turn_rides_the_status_row_until_it_lands() {
    const SAID: &str = "turns go to glm/glm-4.6 when this turn ends";
    for busy in [false, true] {
        let (mut a, _hub) = conversation(busy);
        let seq = a.seq;
        let before = a.screen(W, H);
        a.apply(ServerFrame::Event(env(
            seq + 1,
            boot(
                "model_switch_pending",
                &format!("{SAID}; this one finishes on deepseek/deepseek-chat"),
            ),
        )));
        let during = a.screen(W, H);
        // Nothing above the status row moved: a state the daemon holds is not a row.
        let at = body_still(&[("before", &before), ("pending", &during)]);
        assert!(
            !before[at].contains(SAID),
            "the switch was on the row before the daemon said so: {}",
            before[at]
        );
        assert!(
            during[at].contains(SAID),
            "the pending switch is not on the status row: {}",
            during[at]
        );
        if busy {
            // After the turn's own clock, which is how every other segment on this row is
            // ordered: what the turn is doing, then what else is true of the session.
            let (turn, switch) = (
                during[at].find("Responding").expect("the turn's words"),
                during[at].find(SAID).unwrap(),
            );
            assert!(
                turn < switch,
                "the turn's clock comes first: {}",
                during[at]
            );
        }

        // And it goes when the switch lands - the applied sentence replaces it in the record,
        // and the row stops claiming something is waiting.
        a.apply(ServerFrame::Event(env(
            seq + 2,
            boot(
                "model_switch_applied",
                "the turn has ended, so the switch stands: turns go to glm/glm-4.6 from the next \
                 one on — remote API: the prefix check is skipped; the ledger stays the record",
            ),
        )));
        let after = a.screen(W, H);
        assert!(
            !after.iter().any(|r| r.contains(SAID)),
            "the pending switch outlived the switch that landed:\n{}",
            after.join("\n")
        );
    }
}

/// The pending line carries the two shortcuts while the daemon's row says the switch waits for
/// the turn's end, each a click that sends the verb's own line with the moment; once the row says
/// it waits for a round only `abort now` is left, the fold's moment is spelled out in full with the
/// cancel beside it (that wait alone has no bound), and a landed switch takes line and shortcuts.
#[test]
fn the_pending_line_carries_the_two_shortcuts_and_each_promotes_the_switch() {
    // Wide enough for the whole line: this fixture's clock words are long, and the row cuts from the
    // right, where the shortcuts are.
    const WIDE: usize = 150;
    const SAID: &str = "turns go to glm/glm-4.6 when this turn ends; this one finishes on \
                          deepseek/deepseek-chat";
    const SHORT: &str = "switching to glm/glm-4.6 at turn end";
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.apply(ServerFrame::Event(env(
        seq + 1,
        boot("model_switch_pending", SAID),
    )));
    let bare = a.screen(WIDE, H);
    let at = bare
        .iter()
        .position(|r| r.contains("when this turn ends"))
        .unwrap_or_else(|| panic!("{}", bare.join("\n")));
    assert!(
        bare[at].contains("when this turn ends")
            && !bare[at].contains("next round")
            && !bare[at].contains("abort now"),
        "without the daemon's row the sentence stands alone: {}",
        bare[at]
    );
    let row = |when: &str| ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::MODELS_PENDING_KEY.into(),
            value: "glm/glm-4.6".into(),
            source: String::new(),
            editable: String::new(),
            choices: vec![when.into()],
            tools: Vec::new(),
        }],
    };
    // The cell each word starts at, in terminal columns - the row carries styling.
    let word_at = |screen: &Vec<String>, word: &str| {
        let cells: String = crate::app::keyhints::cells(&screen[at])
            .into_iter()
            .collect();
        let x = cells
            .find(word)
            .unwrap_or_else(|| panic!("{word:?} is not on the row: {cells}"));
        (cells[..x].chars().count() as u16, at as u16)
    };
    a.apply(row("turn-end"));
    let both = a.screen(WIDE, H);
    assert!(
        both[at].contains(SHORT)
            && both[at].contains("next round")
            && both[at].contains("abort now")
            && !both[at].contains("cancel"),
        "the line is the head's short words, with the two shortcuts on it and no cancel: {}",
        both[at]
    );
    for word in ["next round", "abort now"] {
        // The hand shows over each word, read off the frame the pointer will be answered from, and
        // is put away between the two so the second one is an edge too (`clickables`' rule).
        let now = a.screen(WIDE, H);
        let (x, y) = word_at(&now, word);
        a.key(Key::Hover { x, y });
        let lit = a.screen(WIDE, H);
        assert_eq!(
            a.take_pointer(),
            Some(true),
            "no hand over {word:?} at ({x},{y}); the row: {}",
            lit.get(at).map(String::as_str).unwrap_or("")
        );
        a.key(Key::Hover { x: 0, y: 0 });
        a.screen(WIDE, H);
        let _ = a.take_pointer();
    }
    for (word, line) in [
        ("next round", "models glm/glm-4.6 next-round"),
        ("abort now", "models glm/glm-4.6 now"),
    ] {
        let now = a.screen(WIDE, H);
        let (x, y) = word_at(&now, word);
        match a
            .key(Key::Click { x, y })
            .expect("a click on {word:?} sends a line")
        {
            Action::Slash { line: sent } => assert_eq!(sent, line, "a click on {word:?}"),
            other => panic!("a click on {word:?} did something else: {other:?}"),
        }
    }
    // A switch already waiting for a round has one shortcut left, and it is the other one.
    a.apply(row("next-round"));
    let one = a.screen(WIDE, H);
    assert!(
        one[at].contains("switching to glm/glm-4.6 next round")
            && one[at].matches("next round").count() == 1
            && one[at].contains("· abort now"),
        "promoted to a round, only `abort now` is on offer: {}",
        one[at]
    );
    let (x, y) = word_at(&one, "abort now");
    a.key(Key::Click { x, y });
    // The fold's moment: its words are longer than its siblings' and are not cut, and the two
    // moments a click CAN move stay on offer beside them.
    a.apply(row("on-compaction"));
    let fold = a.screen(200, H);
    let at2 = fold
        .iter()
        .position(|r| r.contains("when this session next compacts"))
        .unwrap_or_else(|| panic!("the fold's moment is not on any row:\n{}", fold.join("\n")));
    assert!(
        fold[at2].contains("switching to glm/glm-4.6 when this session next compacts")
            && fold[at2].contains("· next round")
            && fold[at2].contains("abort now")
            && fold[at2].contains("· cancel"),
        "the moment is spelled out in full, with what a click can still move and the cancel: {}",
        fold[at2]
    );
    // The fold's wait is the one with no bound on it - a conversation that stops growing stops
    // folding - so its row is the one that carries the words that call the switch off. They name no
    // target and no moment: the two words are the whole line the head sends.
    let cells: String = crate::app::keyhints::cells(&fold[at2])
        .into_iter()
        .collect();
    let at_word = cells
        .find("cancel")
        .unwrap_or_else(|| panic!("no cancel on the row: {cells}"));
    let (x, y) = (cells[..at_word].chars().count() as u16, at2 as u16);
    a.key(Key::Hover { x, y });
    let lit = a.screen(200, H);
    assert_eq!(
        a.take_pointer(),
        Some(true),
        "no hand over the cancel at ({x},{y}); the row: {}",
        lit.get(at2).map(String::as_str).unwrap_or("")
    );
    match a
        .key(Key::Click { x, y })
        .expect("a click on the cancel sends a line")
    {
        Action::Slash { line: sent } => assert_eq!(sent, "models cancel", "a click on the cancel"),
        other => panic!("a click on the cancel did something else: {other:?}"),
    }
    // And when the switch lands, the line and the shortcuts go together.
    a.apply(ServerFrame::Event(env(
        seq + 4,
        boot(
            "model_switch_applied",
            "the call in flight and its tool calls are done, so the switch to glm/glm-4.6 stands",
        ),
    )));
    a.apply(ServerFrame::Settings { rows: Vec::new() });
    let after = a.screen(WIDE, H);
    assert!(
        !after
            .iter()
            .any(|r| r.contains("abort now") || r.contains("switching to")),
        "the shortcuts outlived the switch that landed:\n{}",
        after.join("\n")
    );
}

/// A daemon older than its store says so in RED on the status row and keeps saying it: the row
/// costs the conversation no line, the span's role and the warning's class both say `Failure`, and
/// it is state rather than a note. Drawn at 160 columns, where the whole sentence fits, not a cut.
#[test]
fn a_daemon_older_than_its_store_says_so_in_red_and_stays() {
    const SAID: &str = "this daemon (schema 33) is older than its store (34) — restart it: \
                        letibot --stop · running /home/dead/bin/letibot-harnessd, built 10-26 \
                        22:39";
    const WIDE: usize = 160;
    for busy in [false, true] {
        let (mut a, _hub) = conversation(busy);
        let before = a.screen(WIDE, H);
        assert!(
            !before.iter().any(|r| r.contains("older than its store")),
            "an ordinary daemon says nothing about the store:\n{}",
            before.join("\n")
        );

        let seq = a.seq;
        a.apply(ServerFrame::Event(env(seq + 1, boot("store_newer", SAID))));
        let during = a.screen(WIDE, H);
        let at = during
            .iter()
            .position(|r| r.contains("older than its store"))
            .unwrap_or_else(|| {
                panic!(
                    "the store's age is not on the screen:\n{}",
                    during.join("\n")
                )
            });
        // It is the status row: the line directly above the composer's box, and the whole
        // sentence is there - the fix included, which is the half a cut would take.
        assert!(
            during[at + 1].trim_start().starts_with('╭'),
            "the store's age is not on the row above the box:\n{}",
            during.join("\n")
        );
        assert!(
            during[at].contains("restart it: letibot --stop"),
            "the fix is not on the row: {}",
            during[at]
        );
        if busy {
            // After the turn's own words, like every other segment of this row: what the turn is
            // doing, then what else is true.
            let (turn, store) = (
                during[at].find("Responding").expect("the turn's words"),
                during[at].find("older than its store").unwrap(),
            );
            assert!(turn < store, "the turn's clock comes first: {}", during[at]);
        }
        // Nothing above it moved - a transient in this row takes no line from the conversation.
        assert_eq!(
            &before[..at],
            &during[..at],
            "the row above the status row moved:\n{}",
            during.join("\n")
        );

        // RED, and by two facts rather than the spelling of a colour code: the transient's role
        // is `Role::Failure`, and the code the daemon sent is classified `Failure` in the one table
        // that decides registers, so a second head cannot classify it quietly either.
        let (text, role, is_notice) = a.transients().remove(0);
        assert!(text.contains("older than its store"), "{text}");
        assert_eq!(role, Role::Failure, "{text}");
        assert!(!is_notice, "the red line is state, not the flash notice");
        assert_eq!(
            letibot_sessionlog::warning::class("store_newer"),
            letibot_sessionlog::warning::Class::Failure,
            "`store_newer` is drawn in the register this row paints red"
        );

        // And it is state, not a note - a minute later the same row still says it, and no
        // notice timer takes it down.
        a.clock(1_000 + 60_000);
        let later = a.screen(WIDE, H);
        assert!(
            later[at].contains("older than its store"),
            "the store's age went away on its own:\n{}",
            later.join("\n")
        );
    }
}

/// A compaction the model asked for, in its three phases: pending says what it waits on, running
/// is a summary turn with a clock, and done is one folded row - the record is never drawn inline,
/// and the header's context is the new base the moment the fork lands.
#[test]
fn a_compaction_is_pending_then_running_then_one_folded_row() {
    let (mut a, _hub) = conversation(false);
    let seq = a.seq;
    let header = |screen: &[String]| screen[0].clone();
    let before = a.screen(W, H);
    assert!(header(&before).contains("1000 ctx"), "{}", header(&before));

    a.apply(ServerFrame::Event(env(
        seq + 1,
        boot(
            "compaction_pending",
            "compaction pending - runs when this turn ends",
        ),
    )));
    let pending = a.screen(W, H);
    still(
        &before,
        &pending,
        &before,
        "Compaction pending - runs when this turn ends",
    );

    a.apply(ServerFrame::Event(env(
        seq + 2,
        boot(
            "compacting",
            "summary turn on k3.1-pro: one record replaces the history when it lands",
        ),
    )));
    a.clock(13_000);
    let running = a.screen(W, H);
    let at = still(&before, &running, &before, "Compacting · summary turn");
    assert!(!running[at].contains("pending"), "{}", running[at]);
    assert!(
        running[at].contains("12.0s"),
        "the clock runs: {}",
        running[at]
    );

    // The summary turn's spend rides the report: its endings never reach a head.
    let spent_before = (a.spent_seen, a.spent_micros);
    let report: letibot_sessionlog::event::CompactionReport =
        serde_json::from_value(serde_json::json!({
            "kind": "compacted",
            "tokens_before": 1000,
            "tokens_after": 300,
            "transcript": "s#t2",
            "resident": 1000,
            "window": 100000,
            "headroom": 1000,
            "cut_off": false,
            "cost_micros_usd": 20800,
            "template": "compaction/2026-11-15",
            "sections": [],
            "tail": {"turns": [], "carried": 0, "because": "", "dropped": 0},
        }))
        .expect("a report");
    // The daemon's order: the fork, which sizes the new base, then the sentence.
    let fork = serde_json::from_value(serde_json::json!({
        "event": "transcript_forked",
        "transcript_id": "s#t2",
        "parent_id": "s#t1",
        "context_after": {"tokens": 300, "estimated": true},
    }))
    .expect("a fork");
    a.apply(ServerFrame::Event(env(seq + 3, fork)));
    a.apply(ServerFrame::Event(env(
        seq + 4,
        SessionEvent::Warning {
            code: "compacted".into(),
            detail: "compacted: 1000 → ≈ 300 tokens, kept a 40-character summary, nothing \
                     dropped, estimated until the next round measures it, on transcript s#t2. \
                     What the model now reads in place of everything before it:\n\n\
                     ## Objective\n- the record body"
                .into(),
            compaction: Some(Box::new(report)),
        },
    )));
    assert_eq!(spent_before, (false, 0), "the fixture's turns are unpriced");
    assert_eq!(
        (a.spent_seen, a.spent_micros),
        (true, 20_800),
        "the meter grows by the summary turn's cost"
    );
    let done = a.screen(W, H);
    let all = done.join("\n");
    assert!(
        !all.contains("Compacting"),
        "the running line ended:\n{all}"
    );
    assert!(!all.contains("pending"), "the pending line ended:\n{all}");
    assert!(
        !all.contains("## Objective"),
        "the record is folded, not spilled:\n{all}"
    );
    assert!(
        !all.contains("the record body"),
        "the record is folded:\n{all}"
    );
    assert!(
        done.iter().filter(|r| r.contains("compacted")).count() <= 1,
        "at most one row:\n{all}"
    );
    assert!(header(&done).contains("300 ctx"), "{}", header(&done));
    assert!(header(&done).contains("$0.02"), "{}", header(&done));
}

/// A fold leaves the prefill bar when the WRITING starts, not when `processed` nears the prompt: the
/// server's last frame can stop short of its own total, and the line sat at `▐▓▓▓▓▌ 99%` for a minute
/// of the summary being written.
#[test]
fn a_fold_leaves_the_prefill_bar_when_the_writing_starts() {
    let (mut a, _hub) = conversation(false);
    let before = a.screen(W, H);
    let seq = a.seq;
    // 232 780 of 232 800, the server's own count: one short of its total.
    let frame = server_frame_of(232_800, 232_780);
    let one_short = |written| fold_frame(232_800, 232_780, written, Some(frame));
    a.clock(26_000);
    a.apply(ServerFrame::Event(env(seq + 1, one_short(0))));
    let reading = a.screen(W, H);
    // And the summary's first tokens, on the SAME prefill count - which is the frame the daemon
    // publishes, its `processed` never having reached the total.
    a.clock(95_000);
    a.apply(ServerFrame::Event(env(seq + 2, one_short(1_400))));
    let writing = a.screen(W, H);
    // And the next one, which must not put the bar back.
    a.apply(ServerFrame::Event(env(seq + 3, one_short(2_100))));
    let later = a.screen(W, H);
    let at = still(&before, &reading, &before, "Compacting half 1 of 2");
    // The premise: the bar's last frame, rounded to 99% while the counts read whole.
    assert!(reading[at].contains("99%"), "{}", reading[at]);
    assert!(
        reading[at].contains("232.8k/232.8k tok read"),
        "{}",
        reading[at]
    );
    assert!(
        writing[at].contains("1400 tokens written"),
        "the line names what was written (beside the prompt's size, which the server named): {}",
        writing[at]
    );
    assert!(
        !writing[at].contains('▐'),
        "and the bar went with the reading: {}",
        writing[at]
    );
    assert!(
        later[at].contains("2100 tokens written") && !later[at].contains('▐'),
        "the writing does not go back to the reading: {}",
        later[at]
    );
}

/// A round whose prompt is OUT and whose door has said nothing says what it is waiting for, not
/// `Responding`, which describes the step AFTER this one.
#[test]
fn a_wait_for_the_first_byte_says_what_it_is_waiting_for() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    // The report as one event: 676,847 tokens to a door this session has never been sent to, the
    // second of three sends, this one given two minutes.
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "glm-coding/glm-5.4".into(),
            host: "api.z.ai".into(),
            tokens: 676_847,
            cold: true,
            attempt: 2,
            of: 3,
            deadline_ms: Some(120_000),
        },
    )));
    a.clock(46_000);
    let row = a.turn_status(W);
    assert!(
        !row.contains("Responding"),
        "the phase word describes a step that has not begun: {row}"
    );
    for fact in [
        "waiting for glm-coding/glm-5.4",
        "676k sent cold",
        "attempt 2 of 3",
        "45s of 2m00s",
    ] {
        assert!(row.contains(fact), "{fact:?} is not on the row: {row}");
    }
    // The first byte takes it down: from then on the row is the turn's own words again, and the
    // wait's clock is not left counting something that has arrived.
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        46_000,
        testing::delta("t1", "here"),
    )));
    let row = a.turn_status(W);
    assert!(row.contains("Responding"), "{row}");
    assert!(!row.contains("waiting"), "{row}");
}

/// The bar for a door that answers neither `return_progress` nor a progress endpoint: the daemon's
/// own guess at the prefill, drawn because a minute and a half of nothing reads as a hang - and
/// labelled, because a number the harness invented beside someone's hardware must never read as the
/// door's measurement. No percentage, no `tok/s`: both claim a measurement.
#[test]
fn a_prefill_the_daemon_guessed_is_drawn_as_a_guess_and_a_measured_frame_takes_it_back() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    // 140 000 tokens out, 102 000 of them this door already held, 10 000 read in 6 s: 38 000 to go
    // at 1 667 a second.
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        7_200,
        estimated_frame(140_000, 102_000, 112_000, 6_000),
    )));
    a.clock(7_200);
    let row = a.turn_status(W);
    assert!(
        row.contains("prefill ~38.0k tok"),
        "the tokens to READ: {row}"
    );
    assert!(
        row.contains("est. 22.8s"),
        "the wait at this door's speed: {row}"
    );
    assert!(
        !row.contains("tok/s"),
        "a guess claims no measured rate: {row}"
    );
    assert!(
        !row.contains("prefill 80%"),
        "the percentage is the measured row's claim: {row}"
    );
    // One frame off the door and the row is the measurement again, percentage and rate and all.
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        8_000,
        SessionEvent::PromptProgress {
            turn_id: "t1".into(),
            progress: letibot_sessionlog::event::PromptProgress {
                total: 140_000,
                cache: 102_000,
                processed: 114_000,
                time_ms: 7_000,
                estimated: false,
            },
        },
    )));
    let row = a.turn_status(W);
    assert!(
        row.contains("prefill 81%"),
        "the measured row is back: {row}"
    );
    assert!(
        !row.contains("est."),
        "the guess is not left on the row: {row}"
    );
    assert!(!row.contains("~38.0k tok"), "{row}");
}

/// An address with nothing behind it is not a slow door. The daemon says so on the attempt
/// that found it, and the wait row - a claim that the prompt is out and being worked on - goes
/// down with it, rather than counting silence up to `27s of 5m00s` for a port that is empty.
#[test]
fn a_refused_connection_takes_the_wait_row_down() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "darwin/darwin-180b".into(),
            host: "127.0.0.1:8083".into(),
            tokens: 114_000,
            cold: true,
            attempt: 1,
            of: 3,
            deadline_ms: Some(300_000),
        },
    )));
    a.clock(27_000);
    assert!(
        a.turn_status(W).contains("waiting for darwin/darwin-180b"),
        "the premise: the wait row is up: {}",
        a.turn_status(W)
    );
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        27_000,
        SessionEvent::Warning {
            code: "endpoint_refused".into(),
            detail: "darwin/darwin-180b refused the connection at 127.0.0.1:8083 — nothing \
                     listens there. Nothing was recorded by the round that failed."
                .into(),
            compaction: None,
        },
    )));
    let row = a.turn_status(W);
    assert!(
        !row.contains("waiting"),
        "the door is not there, so nothing is being waited for: {row}"
    );
    assert!(
        !row.contains("of 5m00s"),
        "and the first-byte deadline is not counting against an empty port: {row}"
    );
}

/// A door this session HAS been sent to is not called cold, and a narrow row keeps the clock: the
/// one fact on it that moves on its own is the last thing it gives up.
#[test]
fn a_second_send_is_not_called_cold_and_a_narrow_row_keeps_the_clock() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "glm-coding/glm-5.4".into(),
            host: "api.z.ai".into(),
            tokens: 676_847,
            // Sent once already: the door may hold the prefix or may have dropped it, and neither
            // is this build's to claim, so the word "cold" is not said.
            cold: false,
            attempt: 3,
            of: 3,
            deadline_ms: Some(240_000),
        },
    )));
    a.clock(62_000);
    let wide = a.turn_status(W);
    assert!(wide.contains("676k sent"), "{wide}");
    assert!(!wide.contains("cold"), "{wide}");
    assert!(wide.contains("1m01s of 4m00s"), "{wide}");
    // At 34 columns the model, the ladder and the size all go, and the clock stays.
    let narrow = a.turn_status(34);
    assert!(narrow.contains("1m01s of 4m00s"), "{narrow}");
    assert!(!narrow.contains("glm-coding"), "{narrow}");
}

/// The door's own word for the line in front of this prompt. A self-hosted model with every slot
/// taken answers NOTHING for minutes, and a row that says only `waiting for X · 212k sent` cannot
/// tell a prompt being worked on from one standing in a queue - the operator watched 132 s of the
/// second with nothing to read. The number is the door's (`SessionEvent::DoorQueue`) and never a
/// reading of progress: the bar, when the door has counters, carries the counters and no queue fact.
#[test]
fn a_door_holding_our_prompt_says_what_stands_ahead_of_it() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "sushi/qwen".into(),
            host: "127.0.0.1:12345".into(),
            tokens: 212_000,
            cold: false,
            attempt: 1,
            of: 3,
            deadline_ms: Some(120_000),
        },
    )));
    a.clock(46_000);
    let row = a.turn_status(W);
    assert!(
        !row.contains("queued"),
        "a door that has said nothing about its queue is drawn as it was: {row}"
    );
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        46_000,
        SessionEvent::DoorQueue {
            host: "127.0.0.1:12345".into(),
            queued: 3,
            seats: None,
            place: None,
        },
    )));
    let row = a.turn_status(W);
    assert!(
        row.contains("3 queued"),
        "the door's number is not on the row: {row}"
    );
    assert!(row.contains("212k sent"), "{row}");
    assert!(
        row.contains("45s of 2m00s"),
        "the clock is still the row's: {row}"
    );
    // A deeper line is said again, and it is the only thing on the row that moved.
    a.apply(ServerFrame::Event(env_at(
        seq + 3,
        46_000,
        SessionEvent::DoorQueue {
            host: "127.0.0.1:12345".into(),
            queued: 5,
            seats: None,
            place: None,
        },
    )));
    let row = a.turn_status(W);
    assert!(row.contains("5 queued"), "{row}");
    assert!(
        !row.contains("3 queued"),
        "the old depth is not left standing: {row}"
    );
    // At 70 columns the size gives way and the queue does not: the queue is WHY this round has not
    // started, the size is a fact about a prompt that left already.
    let mid = a.turn_status(70);
    assert!(mid.contains("5 queued"), "{mid}");
    assert!(!mid.contains("sent"), "{mid}");
    // At 52 the ladder goes and the queue stays with the clock.
    let tight = a.turn_status(52);
    assert!(tight.contains("5 queued"), "{tight}");
    assert!(!tight.contains("attempt"), "{tight}");
    // At 34 the last thing to go is the clock, as on every other width.
    let narrow = a.turn_status(34);
    assert!(narrow.contains("45s of 2m00s"), "{narrow}");
    // The door admits us: `0` is its word for an empty line, and the clause goes down while the
    // wait row keeps everything else it had.
    a.apply(ServerFrame::Event(env_at(
        seq + 4,
        46_000,
        SessionEvent::DoorQueue {
            host: "127.0.0.1:12345".into(),
            queued: 0,
            seats: None,
            place: None,
        },
    )));
    let row = a.turn_status(W);
    assert!(
        !row.contains("queued"),
        "the door said its line is empty: {row}"
    );
    assert!(row.contains("waiting for sushi/qwen"), "{row}");
    // The bar takes the row when the door has counters, and carries no queue fact at all.
    a.apply(ServerFrame::Event(env_at(
        seq + 5,
        46_000,
        SessionEvent::PromptProgress {
            turn_id: "t1".into(),
            progress: letibot_sessionlog::event::PromptProgress {
                total: 4_000,
                cache: 0,
                processed: 1_024,
                time_ms: 3_000,
                estimated: false,
            },
        },
    )));
    let row = a.turn_status(W);
    assert!(!row.contains("queued"), "the bar has the row now: {row}");
    assert!(!row.contains("waiting for"), "the wait row is down: {row}");
}

/// A door that reports this request's own place: the row says where it stands and how far a
/// cache restore has got, and drops the first-byte deadline the headers already answered.
#[test]
fn a_door_that_reports_our_place_says_it_and_the_restore() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "darwin/darwin".into(),
            host: "192.168.1.79:8084".into(),
            tokens: 137_000,
            cold: false,
            attempt: 1,
            of: 3,
            deadline_ms: Some(120_000),
        },
    )));
    a.clock(61_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        61_000,
        SessionEvent::DoorQueue {
            host: "192.168.1.79:8084".into(),
            queued: 3,
            seats: None,
            place: Some(letibot_sessionlog::DoorPlace::Queued {
                position: 3,
                depth: Some(7),
            }),
        },
    )));
    let row = a.turn_status(W);
    assert!(row.contains("queued #3 of 7"), "{row}");
    assert!(!row.contains("3 queued"), "said once: {row}");
    assert!(row.contains("1m00s"), "{row}");
    assert!(
        !row.contains("of 2m00s"),
        "no first-byte deadline runs: {row}"
    );
    let narrow = a.turn_status(40);
    assert!(narrow.contains("queued #3 of 7"), "{narrow}");
    a.apply(ServerFrame::Event(env_at(
        seq + 3,
        61_000,
        SessionEvent::DoorQueue {
            host: "192.168.1.79:8084".into(),
            queued: 0,
            seats: None,
            place: Some(letibot_sessionlog::DoorPlace::Restoring {
                tier: "disk".into(),
                done: 41_000,
                total: 137_000,
            }),
        },
    )));
    let row = a.turn_status(W);
    assert!(row.contains("restoring 41k/137k tokens"), "{row}");
    assert!(!row.contains("queued"), "{row}");
    a.apply(ServerFrame::Event(env_at(
        seq + 4,
        61_000,
        SessionEvent::DoorQueue {
            host: "192.168.1.79:8084".into(),
            queued: 0,
            seats: None,
            place: None,
        },
    )));
    let row = a.turn_status(W);
    assert!(!row.contains("restoring"), "seated: {row}");
}

/// A door that answers its headers late: the daemon has drawn a guessed bar by the time the place
/// comes. The place is the door's word, so the guess gives the row up and does not take it back.
#[test]
fn a_place_that_comes_after_the_guessed_bar_takes_the_row() {
    let (mut a, _hub) = conversation(true);
    let host = "127.0.0.1:8090";
    let mut seq = a.seq;
    let mut say = |a: &mut App, at: u64, event: SessionEvent| {
        seq += 1;
        a.clock(at);
        a.apply(ServerFrame::Event(env_at(seq, at, event)));
        a.turn_status(W)
    };
    let guess = |time_ms: u64| SessionEvent::PromptProgress {
        turn_id: "t1".into(),
        progress: letibot_sessionlog::event::PromptProgress {
            total: 72_400,
            cache: 0,
            processed: 0,
            time_ms,
            estimated: true,
        },
    };
    let place =
        |place: Option<letibot_sessionlog::DoorPlace>, queued: u64| SessionEvent::DoorQueue {
            host: host.into(),
            queued,
            seats: None,
            place,
        };
    let row = say(&mut a, 2_500, guess(1_500));
    assert!(row.contains("prefill"), "the guess is drawn first: {row}");
    let third = letibot_sessionlog::DoorPlace::Queued {
        position: 3,
        depth: Some(3),
    };
    let row = say(&mut a, 18_000, place(Some(third), 3));
    assert!(row.contains("queued #3 of 3"), "{row}");
    assert!(!row.contains("prefill"), "{row}");
    // A guess already on its way when the place was said.
    let row = say(&mut a, 18_100, guess(17_100));
    assert!(row.contains("queued #3 of 3"), "{row}");
    // Out of the line, the bar may come back.
    let row = say(&mut a, 60_000, place(None, 0));
    assert!(!row.contains("queued"), "{row}");
    let row = say(&mut a, 61_000, guess(60_000));
    assert!(row.contains("prefill"), "{row}");
}

/// A request waiting in a door's line shows both facts: its place, and how many of the door's seats
/// are working. The seats give way before the place on a narrow row.
#[test]
fn a_queued_request_shows_the_doors_seats_beside_its_place() {
    let (mut a, _hub) = conversation(true);
    let host = "127.0.0.1:8090";
    let mut seq = a.seq;
    let mut say = |a: &mut App, at: u64, event: serde_json::Value| {
        seq += 1;
        a.clock(at);
        let event: SessionEvent = serde_json::from_value(event).expect("a session event");
        a.apply(ServerFrame::Event(env_at(seq, at, event)));
    };
    say(
        &mut a,
        1_000,
        serde_json::json!({"event": "first_byte", "model": "deepseek41/deepseek", "host": host,
            "tokens": 72_400, "cold": true, "attempt": 1, "of": 3, "deadline_ms": null}),
    );
    say(
        &mut a,
        18_000,
        serde_json::json!({"event": "door_queue", "host": host, "queued": 2,
            "place": {"at": "queued", "position": 2, "depth": 3},
            "seats": {"busy": 4, "total": 4}}),
    );
    let row = a.turn_status(W);
    assert!(row.contains("queued #2 of 3"), "{row}");
    assert!(row.contains("seats 4/4 busy"), "{row}");
    let narrow = a.turn_status(26);
    assert!(narrow.contains("queued #2 of 3"), "{narrow}");
    assert!(!narrow.contains("seats"), "{narrow}");
    // A depth read off the door's own gauges carries the seats too.
    say(
        &mut a,
        19_000,
        serde_json::json!({"event": "door_queue", "host": host, "queued": 5,
            "seats": {"busy": 4, "total": 4}}),
    );
    let row = a.turn_status(W);
    assert!(row.contains("queued behind 5"), "{row}");
    assert!(row.contains("seats 4/4 busy"), "{row}");
    say(
        &mut a,
        20_000,
        serde_json::json!({"event": "door_queue", "host": host, "queued": 0}),
    );
    let row = a.turn_status(W);
    assert!(!row.contains("seats"), "{row}");
}

/// A fresh SEND is a new prompt out of the door, so a depth read for the attempt before it is a
/// sentence about a request that is no longer the one waiting. The door says the line again if it
/// is still holding requests.
#[test]
fn a_retry_does_not_keep_the_depth_of_the_send_it_replaced() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "sushi/qwen".into(),
            host: "127.0.0.1:12345".into(),
            tokens: 212_000,
            cold: false,
            attempt: 1,
            of: 3,
            deadline_ms: Some(120_000),
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        1_000,
        SessionEvent::DoorQueue {
            host: "127.0.0.1:12345".into(),
            queued: 3,
            seats: None,
            place: None,
        },
    )));
    assert!(a.turn_status(W).contains("3 queued"));
    a.clock(61_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 3,
        61_000,
        SessionEvent::FirstByte {
            model: "sushi/qwen".into(),
            host: "127.0.0.1:12345".into(),
            tokens: 212_000,
            cold: false,
            attempt: 2,
            of: 3,
            deadline_ms: Some(120_000),
        },
    )));
    let row = a.turn_status(W);
    assert!(
        !row.contains("queued"),
        "the second send is a new prompt, and the depth was the first one's: {row}"
    );
    assert!(row.contains("attempt 2 of 3"), "{row}");
}

/// The first-byte wait holds one state - queued once the door names a depth, else waiting -
/// and the events about it (the slow notice, a stall, a filling tick, an activity change) do not
/// drive the tone back to green or put another state on the row.
#[test]
fn a_first_byte_wait_holds_one_state_and_tone_across_its_events() {
    let (mut a, _hub) = conversation(true);
    let seq = a.seq;
    let wait_row = |a: &App| {
        let line = a.turn_line(W);
        (line.plain(), line.spans[0].style.top())
    };
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_000,
        SessionEvent::FirstByte {
            model: "deepseek41/deepseek-v4.1-flash".into(),
            host: "192.168.1.79:8090".into(),
            tokens: 217_000,
            cold: false,
            attempt: 1,
            of: 3,
            deadline_ms: Some(300_000),
        },
    )));
    let (text, role) = wait_row(&a);
    assert!(
        text.contains("waiting for deepseek41/deepseek-v4.1-flash"),
        "the wait row did not name the model: {text}"
    );
    assert!(!text.contains("queued"), "{text}");
    assert_eq!(role, Role::Success, "a fresh wait is green: {text}");

    // The door names its queue: queued wins over waiting while the depth is known.
    a.clock(3_000);
    a.apply(ServerFrame::Event(env_at(
        seq + 2,
        3_000,
        SessionEvent::DoorQueue {
            host: "192.168.1.79:8090".into(),
            queued: 1,
            seats: None,
            place: None,
        },
    )));
    let (text, role) = wait_row(&a);
    assert!(
        text.contains("queued behind 1 at 192.168.1.79:8090"),
        "{text}"
    );
    assert!(text.contains("attempt 1 of 3"), "{text}");
    assert!(text.contains("2s of 5m00s"), "{text}");
    assert_eq!(role, Role::Success, "{text}");

    // Past the slow threshold the tone is pending, and the events that publish during a held
    // first byte do not reset it or change the state the row is showing.
    a.clock(20_000);
    let (text, role) = wait_row(&a);
    assert!(text.contains("queued behind 1"), "{text}");
    assert_eq!(role, Role::Pending, "the slow wait is pending: {text}");
    let events = vec![
        (
            "the slow notice",
            SessionEvent::Warning {
                code: "model_slow_first_byte".into(),
                detail: "no answer yet".into(),
                compaction: None,
            },
        ),
        (
            "the stall trouble",
            SessionEvent::ProviderTrouble {
                kind: "stall".into(),
                model: "deepseek41/deepseek-v4.1-flash".into(),
                detail: "silent".into(),
                reset_ms: None,
                count: 1,
                switched_to: None,
            },
        ),
        (
            "a filling tick",
            filling("warming deepseek41/deepseek-v4.1-flash", 1, 10),
        ),
        (
            "the activity list",
            SessionEvent::ActivityChanged {
                activity: letibot_sessionlog::activity::Activity::of(vec![
                    letibot_sessionlog::activity::Waiting::Turn,
                ]),
            },
        ),
    ];
    for (at, (what, event)) in events.into_iter().enumerate() {
        a.apply(ServerFrame::Event(env_at(
            seq + 3 + at as u64,
            20_000,
            event,
        )));
        let (text, role) = wait_row(&a);
        assert!(
            text.contains("queued behind 1 at 192.168.1.79:8090"),
            "{what} changed the wait's state: {text}"
        );
        assert!(!text.contains("waiting for"), "{what}: {text}");
        assert_eq!(role, Role::Pending, "{what} reset the wait's tone: {text}");
        let (screen_row, _) = a.status_row(160);
        assert!(
            screen_row.contains("queued behind 1") && !screen_row.contains("Warming"),
            "{what} put another state on the status row: {screen_row}"
        );
    }

    // The door admits the prompt: the wait keeps its pending tone and takes back its waiting
    // spelling.
    a.apply(ServerFrame::Event(env_at(
        seq + 7,
        20_000,
        SessionEvent::DoorQueue {
            host: "192.168.1.79:8090".into(),
            queued: 0,
            seats: None,
            place: None,
        },
    )));
    let (text, role) = wait_row(&a);
    assert!(
        text.contains("waiting for deepseek41/deepseek-v4.1-flash"),
        "{text}"
    );
    assert!(!text.contains("queued"), "{text}");
    assert_eq!(role, Role::Pending, "{text}");
}

/// `/remote-control on` is a durable mark on the status row while the session is exposed,
/// so an exposed conversation is never one the operator forgot about. The row clears when the
/// settings say off.
#[test]
fn remote_control_on_draws_a_mark_on_the_status_row() {
    let row = |value: &str| letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::REMOTE_CONTROL_KEY.into(),
        value: value.into(),
        source: "this session's row".into(),
        editable: "`/remote-control on|off`".into(),
        choices: Vec::new(),
        tools: Vec::new(),
    };
    let (mut a, _hub) = conversation(false);
    let before = a.screen(W, H);
    assert!(
        !before.iter().any(|r| r.contains("remote-control")),
        "not exposed, no mark:\n{}",
        before.join("\n")
    );
    a.apply(ServerFrame::Settings {
        rows: vec![row("on")],
    });
    let during = a.screen(W, H);
    let at = during
        .iter()
        .position(|r| r.contains("remote-control on"))
        .unwrap_or_else(|| panic!("no mark on the screen:\n{}", during.join("\n")));
    assert!(
        during[at].trim_start().starts_with('╰'),
        "the mark is a chip on the composer's bottom edge:\n{}",
        during.join("\n")
    );
    assert_eq!(
        &during[..at - 1],
        &before[..at - 1],
        "the chip takes no row of its own"
    );
    a.apply(ServerFrame::Settings {
        rows: vec![row("off")],
    });
    let after = a.screen(W, H);
    assert!(
        !after.iter().any(|r| r.contains("remote-control on")),
        "off clears the mark:\n{}",
        after.join("\n")
    );
}
