//! The conversation's window: which rows of the transcript are on the screen, from the
//! anchor the reader holds or the bottom they follow.

use crate::app::*;
use crate::ui::render::{RenderConfig, row_strings, trim_to, visible_width};
use crate::ui::*;
use letibot_sessionlog::view::{CallState, TurnState};
use letibot_transcript::TranscriptItem;

impl App {
    /// The conversation while a switch is in flight: the wait, and nothing of the session being left. The cat used
    /// to be pushed after every row of the session being left, which reads as the parent's conversation with a
    /// wait squeezed under it.
    fn switch_wait(&mut self, room: usize, cfg: &RenderConfig) -> Vec<String> {
        self.file_rows.clear();
        self.notice_rows.clear();
        self.card_rows.clear();
        self.call_rows.clear();
        self.picture_rows.clear();
        self.payload_rows.clear();
        self.marker_rows.clear();
        self.background_rows.clear();
        self.picture_refs.clear();
        self.mermaid_rows.clear();
        self.mermaid_refs.clear();
        self.proposal_rows.clear();
        self.proposal_refs.clear();
        self.view_top = 0;
        self.view_room = room;
        self.view_pad = 0;
        let elapsed = self.now_ms.saturating_sub(self.attach_started_ms);
        let mut rows = row_strings(
            &rano::agent::screens::attaching(elapsed, room, cfg.width),
            cfg.palette(),
        );
        // Named, because the whole defect was two sessions on one screen with nothing saying
        // which was which. The reader can check the name against the row he pressed Enter on.
        let to = self.switching_to().unwrap_or_default();
        let from = self.session_label(&self.session_id);
        rows.extend(row_strings(
            &rano::agent::screens::system_row(
                "switch",
                &format!("leaving {from} for {to} — waiting for the daemon to answer"),
                // The body is drawn two columns in (the gutter), and `wrap` cuts at the width it
                // is given: `cfg.width` would clip the last words rather than fold them.
                cfg.width.saturating_sub(2),
            ),
            cfg.palette(),
        ));
        // The frame keeps the tail, because the sentence is the point: `attaching` pads itself to `room / 2`
        // blanks above the cat, which only holds while nothing follows it, and `main_area` truncates to the body's
        // height. The padding goes instead.
        let over = rows.len().saturating_sub(room);
        rows.drain(..over);
        self.body_len = rows.len();
        rows
    }

    /// The visible `room` lines of the body, and nothing else built.
    ///
    /// # The invariant this frame keeps
    ///
    /// Between two frames a row of the conversation moves only when content is APPENDED, and only
    /// by the rows appended. A row above the foot never re-wraps, opens, folds or is inserted; a
    /// transient never comes and goes. So a row that will grow later either RESERVES its final
    /// height when it is first drawn, or is drawn only at a SETTLE POINT - the moment content that
    /// belongs to it has arrived.
    ///
    /// Two things may move it besides the transcript's own growth, and both are the reader's: a
    /// fold they work (`/t`, ctrl-v) and a resize, which re-measures every row.
    ///
    /// The facts that may move it are the transcript's own: a row landing (announced, then filled)
    /// and the answer or the thinking streaming into the live pane. Everything else - the line
    /// count inside a run marker, a call's spinner, a call being written, the prefill bar - is a
    /// segment of the one status row or of a row that has already reserved its height.
    /// `app::tests::bottom` replays a recorded streaming turn frame by frame and fails on the first
    /// frame that breaks it.
    pub(crate) fn body_window(&mut self, room: usize) -> Vec<String> {
        let cfg = self.cfg.clone();
        let (think, tool) = (self.reasoning, self.tools);
        let raw = self.raw_calls;
        if self.hist_width != cfg.width {
            self.hist_width = cfg.width;
            self.invalidate_history();
        }
        // A child's page takes the body: the rows this head holds are the parent's, and the screen is
        // showing a child that has none of its own. Before the switch arm because a page is not a trip,
        // and the wait the switch draws has nothing to wait for here. See [`App::child_page_window`].
        if self.the_page_child().is_some() {
            return self.child_page_window(room, &cfg);
        }
        // A switch is a wait, and the rows this head holds belong to the session it is leaving: the walk below
        // renders those rows, so while a switch is in flight none of it is the frame. See [`App::switch_wait`].
        if self.leaving() {
            return self.switch_wait(room, &cfg);
        }
        // Rows and notes interleaved in the order they happened: a note anchored at row N renders between rows
        // N-1 and N. Destructured rather than indexed through `self`, so a row renders while the lines are being
        // appended and the tool-target table read.
        let superseded = !matches!(
            self.turn.as_ref().and_then(|t| t.state.as_ref()),
            Some(TurnState::Running) | None
        ) && self.turn.as_ref().is_some_and(|t| {
            // And the transcript has taken over only when every call of the round has its ROW: a
            // call the pane still draws is the conversation's for as long as the row it will become
            // is not there, or the card leaves a frame early and the line it held goes with it.
            t.settled_calls >= t.calls.len()
                && !t.appended.is_empty()
                && t.appended.iter().all(|id| {
                    self.items
                        .iter()
                        .find(|r| &r.item_id == id)
                        .is_some_and(|r| r.item.is_some())
                })
                && t.calls
                    .iter()
                    .all(|c| matches!(c.state, CallState::Finished { .. }))
        });
        // Following the tail means showing its end. A buffer that stopped short of the session is
        // a window the reader left behind, and drawn as if it followed it would put a row from
        // however long ago at the foot of the screen as the newest one.
        if self.anchor.is_none() && self.hist_ceiling.is_some() {
            self.reanchor_at_tail(room);
        }
        // A conversation too big to walk is rendered from its end and the held row rendered down to it: the
        // frame's half of [`App::render_held`], which is where the bootstrap lives now so a scroll key between
        // frames can run the same two steps.

        // The background runs first (`app::background`): the walks and the click tables read this
        // index, and the cache is rewound to the first run it holds in another shape than this frame
        // draws - before the tail is rendered, since the backward walk draws the same runs.
        self.background = crate::ui::transcript::background::BackgroundIndex::of(
            &self.items,
            self.visibility,
            &self.bound_prompts,
        );
        let drawn = self.background_drawn();
        self.rewind_background(&drawn);
        self.render_held(room);
        // The one row `ctrl-v` can act on, read once here rather than per row inside
        // the walk below - and before the walk's own borrow of `self`, which is why it is
        // not beside the rest of the tail's inputs. See [`ItemCtx::payload_newest`].
        let newest_payload = self.newest_payload_row();
        // The rows the live pane is still drawing. An assistant row in this set does not draw its own unsettled
        // calls: the pane below draws them with a spinner and a clock, and both above and below would be a
        // duplicate and, while the call runs, false.
        let live = live_work(self.turn.as_ref(), &self.items, superseded);
        let boundary = self.run_boundary();
        // A change in the live counts puts them in a cached row, so it invalidates that row: the walk bakes the
        // marker into `hist_lines` and nothing in that cache moves when the counts move, since the counts are not
        // rows.
        let facts = MarkerFacts {
            live,
            run: self.newest_run_row(&live),
        };
        if facts != self.marker_facts {
            let left = self.marker_facts.run;
            self.marker_facts = facts;
            // From the EARLIER of the two rows: a rebuild is from row k onward, so rewinding to the row the
            // colour was on re-renders it and the run that now owns the work, which is cheaper than a second
            // mechanism for taking one colour off one row.
            if let Some(row) = [left, facts.run].into_iter().flatten().min()
                && !self.items.is_empty()
            {
                // Clamped, because the run the live work belongs to may have no row yet:
                // `newest_unseen_run` answers `items.len()`, its own spelling of *there is no row*.
                let row = row.min(self.items.len() - 1);
                let from = self.round_head(row);
                self.invalidate_history_from(from);
            }
        }
        let in_flight: std::collections::HashSet<String> = if superseded {
            std::collections::HashSet::new()
        } else {
            self.turn
                .as_ref()
                .map(|t| t.appended.iter().cloned().collect())
                .unwrap_or_default()
        };
        // And the turn's rows - see the sibling set in `fill_backward_until`, and
        // [`TurnPane::turn_rows`] for the defect this distinction is.
        let turn_rows: std::collections::HashSet<String> = self
            .turn
            .as_ref()
            .map(|t| t.turn_rows.iter().cloned().collect())
            .unwrap_or_default();
        // Last frame's foot marker is last frame's: the walk below finds this frame's, and the pane's
        // count is added after it.
        self.foot_marker = None;
        // The replay instrument's term, not the bill's: `body_len` is `reserve` and the trailing blanks
        // alone, so this only tells `bottom::Mark` which frame it is looking at.
        self.marker_drawn = false;
        // Is a run of hidden ROWS the transcript's foot - a marker owed with no reply to stand under
        // it? The newest stretch of undrawn rows reaching the end of `items` is the only run that is:
        // `newest_unseen_run` answers a stretch that either hides a row or carries the live tail, and
        // `facts.run`'s `items.len()` spelling means the live work has no row yet (the pane's count,
        // not a run). Not a run a compaction note stands for: it draws no marker, so it owes no row.
        // Measured 2026-12-03: with a landed reply over 21 hidden thoughts, the marker was
        // GLUED to the last line the walk drew and sat at column 80 of a 160-column pane.
        // A reply streaming, or a prompt this head sent that has no row yet: either is drawn after
        // the landed rows, so a run at their end is work BEFORE it and the live work is not its.
        // The prompt only for a run of an EARLIER turn: a steer queued mid-turn waits for the step
        // boundary, and the work still in flight is the run's own.
        let pane_text = !superseded && self.turn.as_ref().is_some_and(|t| !t.text.is_empty());
        let run_is_this_turns = facts.run.is_some_and(|start| {
            self.items[start.min(self.items.len())..]
                .iter()
                .any(|it| turn_rows.contains(it.item_id.as_str()))
        });
        self.drawn_after_rows =
            pane_text || (!self.pending_prompts.is_empty() && !run_is_this_turns);
        let run_at_the_foot = !self.drawn_after_rows
            && facts.run.is_some_and(|start| {
                start < self.items.len()
                    && unseen_run_at(&self.runs_index(), live, start).is_some_and(|(s0, end)| {
                        s0 == start && end == self.items.len() && !self.fold_summary_run(s0, end)
                    })
            });
        // Does this frame keep a ROW for the run marker? The rung that hides the working, a reader on the
        // tail, and something for the marker to stand for: a reply streaming into the pane (whose trailing
        // air is the blank the counts sit UNDER), work in flight with no row yet (the pane's own count), or
        // a run of hidden rows at the foot. ONE answer, read by the walk (`at_the_foot`), by the repaint of
        // the run it hands up, and by the trim at the foot. The row the counts stand in is the frame's
        // whether or not they are painted there, which is what keeps them at the LEFT EDGE of that row
        // instead of glued to the last line above it.
        //
        // AND THAT COSTS A ROW, which is the operator's question and is billed out loud. The counts stand
        // in a row of their own UNDER the air, so their FIRST appearance costs one line while a reply
        // streams (prose / air / counts / margin, where the glued shape was prose+counts / margin) and
        // two when nothing has streamed (the air a quiet frame would have spent as the margin, the
        // counts' row, and then the margin again). A count changing costs nothing, and its going gives
        // the row back. Measured 2026-12-03: the smaller shape - the counts written INTO the frame's own
        // `gap`, with no row of their own - is the operator's defect (glued to the prompt, to the reply's
        // last line of prose, to a `[meanwhile]` card's last row), and one that reserves nothing loses
        // the margin (`the_run_markers_row_stays_at_the_foot_through_the_whole_turn` reports the counts
        // at `status - 1`).
        //
        // Armed by a fact that arrives with CONTENT (a call proposed, a byte streamed, a row landed), so
        // the row it adds is never a row a quiet frame grew; `run_at_the_foot` outlives both the turn and
        // `superseded`, because a landed run of hidden rows owes its marker either way.
        let work_is_drawn = (live.work() > 0 && !superseded) || pane_text;
        self.marker_row = self.visibility.hides_the_working()
            && self.hist_ceiling.is_none()
            && self.items_below == 0
            && (run_at_the_foot || work_is_drawn);
        // A run that was the foot's last frame and is not this frame's - its rows opened, a rung that
        // hides nothing, a row drawn under it - has to be drawn again as ROWS, and the walk below is
        // what draws. So this is decided BEFORE the walk: done afterwards, the invalidation threw away
        // the lines the walk had just drawn and the operator got an empty conversation until the next
        // event (measured 2026-12-03: a rung switch and a click on the marker each drew a blank frame).
        if let Some(start) = self.foot_run {
            let runs = self.runs_index();
            let open_run = run_open_at(&runs, live, self.payload_sel.as_deref(), start);
            let still = (self.marker_row && !open_run && !self.drawn_after_rows)
                .then(|| unseen_run_at(&runs, live, start))
                .flatten()
                .is_some_and(|(s0, e0)| s0 == start && e0 == self.items.len());
            if !still {
                self.foot_run = None;
                if start < self.items.len() {
                    let from = self.round_head(start);
                    self.invalidate_history_from(from);
                    // In tail mode there are no marks to rewind to, so the invalidation throws the
                    // whole window away; the frame's own bootstrap is what a walk from row 0 over a
                    // long session is the cost this avoids (see `App::render_held`).
                    self.render_held(room);
                }
            }
        }
        self.walk_history(
            &cfg,
            think,
            tool,
            raw,
            &newest_payload,
            live,
            &in_flight,
            &turn_rows,
            boundary,
        );
        // The budget `release_below` set is spent by the walk that used it, and no other frame's.
        self.walk_ahead = usize::MAX;

        // `walk_carried_live`: the walk already folded the in-flight counts into this turn's run, so a
        // marker here would be a second one. A run a compaction note stands for drew none, so the counts
        // stay the pane's own.
        let runs = RunIndex::of(
            &self.items,
            self.visibility,
            &self.bound_prompts,
            self.reasoning,
            boundary,
        );
        let walk_carried_live = live.work() > 0
            && !self.drawn_after_rows
            && facts.run.is_some_and(|start| {
                unseen_run_at(&runs, live, start).is_some_and(|(s0, e0)| {
                    s0 == start
                        && run_carries_live(&self.items, &turn_rows, s0, e0, boundary)
                        && !self.fold_summary_run(s0, e0)
                })
            });
        if std::env::var("LETIBOT_MARKER_DEBUG").is_ok() {
            let shown: Vec<(usize, usize)> = (0..self.items.len())
                .filter_map(|k| unseen_run_at(&runs, live, k).filter(|(s0, _)| *s0 == k))
                .collect();
            eprintln!(
                "MARKER walk_carried_live={walk_carried_live} pane_turn={:?} \
                 live(calls={}, running={}, think={}) runs={} items={} appended={:?}",
                self.turn.as_ref().map(|t| t.turn_id.clone()),
                live.calls,
                live.running,
                live.think_lines,
                shown.len(),
                self.items.len(),
                self.turn
                    .as_ref()
                    .map(|t| t.appended.clone())
                    .unwrap_or_default(),
            );
        }
        // The live pane's count is NOT joined onto the last line the transcript drew. That door
        // (`live_joins`, and the `live_join` undo that went with it) glued the counts onto the end of
        // whatever the last speech row said - measured 2026-12-03, `[1 tool call, 1 thinking line]` at
        // column 80 of a 160-column pane, the operator's *floating in the middle of the screen* - and it
        // is not needed: `count_at_the_foot` gives the counts a row of their own under the frame's air,
        // at that row's LEFT EDGE. ONE door for one marker, at the price of that row.

        // The walk's foot marker, repainted from the run it stands for. The walk does not draw it as a
        // line (`foot_run`, above), and it cannot be remembered as a painted string either: the walk is
        // incremental, so a frame that appends a row BELOW the run - a reply's row announced, which draws
        // nothing - never walks the run again, and the marker blinked out on the next frame.
        //
        // The ONE exception is an OPEN run: its marker is the header of the rows it lifted, and it is
        // drawn in place as the run's first line - the same predicate the walk reads, or the counts
        // would be drawn twice, once over the rows and once under them.
        if let Some(start) = self.foot_run {
            let open_run = run_open_at(&runs, live, self.payload_sel.as_deref(), start);
            let at_the_foot = self.marker_row && !open_run && !self.drawn_after_rows;
            let still = at_the_foot
                .then(|| unseen_run_at(&runs, live, start))
                .flatten()
                .filter(|(s0, e0)| *s0 == start && *e0 == self.items.len());
            match still {
                Some((s0, e0)) => {
                    let live_here = facts.run == Some(s0)
                        && run_carries_live(&self.items, &turn_rows, s0, e0, boundary);
                    self.foot_marker = Some(
                        hidden_run_marker(
                            &self.items,
                            s0,
                            e0,
                            self.visibility,
                            &self.cfg,
                            facts.run == Some(s0),
                            facts,
                            live_here,
                            think,
                        )
                        .painted(&self.cfg),
                    );
                }
                None => {
                    // Not the foot's this frame either, which the walk decided for itself (its own
                    // `at_the_foot` arm cleared the field before this frame's lines were drawn). Nothing
                    // is thrown away here: an invalidation at this point would land on the lines the walk
                    // has already drawn.
                    self.foot_run = None;
                }
            }
        }

        // The frame owes a run marker at its foot when no run of rows has carried the work in
        // flight: the pane's own count. One row, one door - the walk's marker (`foot_marker`, set
        // above) or this one - and `window::body_window` draws whichever the frame has, in a row of
        // its own under the frame's air (`count_at_the_foot`).
        let pane_foot = !superseded
            && self.visibility.hides_the_working()
            && live.work() > 0
            && !walk_carried_live
            && self.hist_ceiling.is_none()
            && self.items_below == 0;
        if pane_foot && self.foot_marker.is_none() {
            self.foot_marker = Some(
                Marker::new(
                    live.calls,
                    live.think_lines,
                    // No events: this marker stands for work with no row yet, and an event is
                    // a row the rung DID hide. See [`COUNT_RUNGS`].
                    0,
                    true,
                    marker_carries_live(live),
                    marker_room(self.cfg.width),
                )
                .painted(&self.cfg),
            );
        }
        // The reply's air is the row ABOVE the counts, and the MARGIN is the blank under them: three rows
        // where the glued shape had two. So the counts' FIRST appearance costs that one row, a count
        // changing costs nothing (a number is not a line), and their going gives the row back. The
        // transcript still ends on `room - 2` with its blank on `room - 1` in every state. See the trim
        // below and [`App::marker_row`].
        let reserve = self.marker_row;

        // Scrolling up back-fills: a belt to `scroll_up`'s braces, catching anything that moved the scroll
        // without a key - a click, a restore, a test setting `scroll` directly. It asks for a screen beyond
        // `scroll`, as that key does.
        if self.scroll > 0 && self.hist_floor > 0 {
            self.fill_backward(self.scroll + room + TAIL_SLACK);
        }
        // The window has a budget, and everything this frame drew is in it. Run after the walks
        // and the fill above, so what is measured is what the head would go on holding.
        self.trim_held(room);
        // And the lines those rows were drawn as are a window too: the second bound, run last so it
        // measures everything the frame put in the buffer.
        self.trim_history(room);
        // And when the reader has scrolled up past the oldest row this head holds, the daemon answers the rows above in
        // pages. `hist_floor == 0` alone means *everything I hold is rendered*, also true at the tail of a short session,
        // so the ask needs the reader to have left the tail as well.
        if self.hist_floor == 0 && (self.scroll > 0 || !self.following()) {
            self.ask_for_rows_above();
        }
        // And the same at the other end: a reader at the end of what is held, with the session gone
        // on below it, has a tail one page away in the direction the session runs.
        if self.anchor.is_none() {
            self.ask_for_rows_below();
        }

        // One walk, two numbers, and the numerator cannot exceed its denominator: how many rows have arrived out
        // of how many there are, both counted off one pass over `items`. The version this replaces kept a
        // high-water mark and reported `97 of 4 rows`.
        let arrived = self.items.iter().filter(|i| i.item.is_some()).count();
        let outstanding = self.items.len() - arrived;
        // Nothing missing means the bulk announcement is complete, so the trigger
        // clears itself rather than leaving a line to be aged out by a clock.
        if outstanding == 0 {
            self.bulk = None;
        }
        let now_ms = self.now_ms;

        // The anchor, before the frame borrows anything: a held row the replacement took away is found again by
        // its own words or said to be gone, and the reader is moved to the tail when the new transcript does not
        // carry it. Both need `&mut self`.
        self.repair_anchor();

        // A carry in flight, and the line the window holds while it lands: read before the disjoint borrow below
        // because the anchor's own arm needs it and it is a field that arm cannot reach. See [`App::carry`].
        let carrying = self.carry.as_ref().map(|c| c.line);

        // Read before the disjoint borrow below, for the same reason: it asks the rows
        // which announcements are already drawing an echo. See `App::bound_prompts`.
        let echoes_on_screen = self.echoes_on_screen();
        // What a click lifted, read before the frame borrows the history. It is one field
        // (`App::lift`) read against the run `payload_sel` names - see `App::lifted`, which is
        // the one reader - and it is taken here because `hist_lines` is lent to the frame below.
        let lifted = self.lifted();
        // Whether the daemon is restoring this session, asked here for `lifted`'s reason: a prompt
        // queued now waits on the restore, and the echo below says so. See [`App::restore_in_flight`].
        let restoring = self.restore_in_flight().is_some();
        // Disjoint field borrows, so the history can be lent to the frame while the
        // block caches are still being written to.
        let App {
            hist_lines,
            turn,
            // The anchor's own inputs, and the rung. Taken apart here rather
            // than read through `self` further down, because `hist_lines` is lent to the
            // frame below and a `&self` method would need the whole of it back.
            items,
            spans,
            scroll,
            anchor,
            visibility,
            ..
        } = self;
        let vis = *visibility;
        // Room for the segments this frame will actually push: a live frame adds the gap, the echo block, the
        // pane and the chrome, and `vec![…]` starts at capacity 1, so the pushes past the first few are
        // reallocations on a per-frame path. A guess, and a cheap one.
        let mut segs: Vec<Seg<'_>> = Vec::with_capacity(8);
        segs.push(Seg::Borrowed(hist_lines));
        // The history does not end with a blank (separators go before a row), so the live pane brings
        // its own. An array on the stack, since `String::new()` allocates nothing.
        let gap: [String; 1] = [String::new()];
        if !hist_lines.is_empty() {
            segs.push(Seg::Borrowed(&gap));
        }

        // A window that stops short of the session draws nothing of its tail, and says where the tail is. Rows let go of
        // as lines (the ring) and whole (the byte window a parked reader kept a screen of) put the tail below the window.
        // Counted here, after the walks and trims, so the seam and the pane are this frame's facts.
        let unheld = items.len().saturating_sub(self.hist_upto);
        let below = self.hist_ceiling.map_or(0, |_| unheld) + self.items_below;
        let parked = below > 0;
        let below_seam: Vec<String> = if parked {
            row_strings(
                &rano::agent::screens::system_row(
                    "window",
                    &format!(
                        "{below} row(s) below this window — \u{2193} comes down to them, and the \
                         working is under the newest of them",
                    ),
                    cfg.width,
                ),
                cfg.palette(),
            )
        } else {
            Vec::new()
        };
        if parked {
            segs.push(Seg::Borrowed(&below_seam));
        }

        // The queued echo is split by one fact and the fact decides where it is drawn: words nothing has taken
        // go to the tail, below the live pane, because nothing under them is an answer to them; once the daemon
        // takes them they move into their row's own place.
        let mut tail_echo: Vec<String> = Vec::new();
        let open = tool.is_open();
        // The operator's own `!` command, in flight: the line as it was typed, `running` and a clock
        // where its echo said `queued`, or the head's own word from the key that asked something of
        // it - `interrupting…` from Esc, `moving to the background…` from ctrl-o - until the rows
        // answer. Above the echoes still waiting, being the older line; the run's own row is what
        // replaces it.
        if !parked && let Some(run) = &self.operator_run {
            let word = if run.interrupting.is_some() {
                INTERRUPTING
            } else if run.moving.is_some() {
                MOVING
            } else {
                RUNNING
            };
            let mark = running_mark_as(word, run.started_at, now_ms);
            tail_echo.extend(queued_lines(&run.line, &cfg, &mark, open));
        }
        // The prompts this head has sent that the transcript does not hold yet. See
        // `pending_prompts` for why this is the head's own queue and not the hub's.
        if self
            .turn_prompt_echo
            .as_deref()
            .is_some_and(|e| !self.pending_prompts.iter().any(|p| p == e))
        {
            self.turn_prompt_echo = None;
        }
        let turn_prompt = self.turn_prompt_echo.clone();
        if !parked && !self.pending_prompts.is_empty() {
            // The air goes after the echo and not before it, because that is where a landed row's air is: a row in
            // `hist_lines` has its blank below it, and an echo's blank in front put it one row higher than the row
            // that replaces it.
            let mut taken: Vec<String> = Vec::new();
            let unconfirmed = self.unconfirmed.clone();
            // What the daemon is busy with instead, when it has said: a named fill, or a fold
            // (`CompactionProgress`), which holds the worker the same way.
            let booting = self.booting.is_some();
            let filling_now = self
                .filling
                .as_ref()
                .map(|(what, ..)| what.clone())
                .or_else(|| self.compacting.as_ref().map(|_| "compacting".to_string()));
            // The pieces the rows above are already drawing, taken out of the queue: computed once for the whole
            // queue, since a claim is spent and two entries reading the same must not both claim one line.
            for (i, drawn, claimed_by) in
                unclaimed_prompts(&self.pending_prompts, &echoes_on_screen)
            {
                // The mark follows the words this row is drawing: a remainder draws what the row above does not,
                // so it asks under the text that claimed it, as the row itself did. Its own words would answer
                // differently the moment the entry grew.
                let key = claimed_by.as_deref().unwrap_or(&self.pending_prompts[i]);
                // `queued` is not true once the row is on screen, and the mark is about the row: the reply streams
                // as `Delta` and the prompt's row is announced as an id, so the reply is always the faster one.
                let mark = match claimed_by {
                    Some(_) => UNCONFIRMED,
                    None => echo_mark(&unconfirmed, key, false),
                };
                // And what it is queued behind, when the daemon has said: a `/reseat` can hold the worker for
                // minutes, and a bare `queued` under it reads like a daemon that stopped listening. While a fill is
                // named, the line says so.
                let mark = match claimed_by {
                    Some(_) => mark.to_string(),
                    // A prompt queued while the daemon restores this session waits on the restore,
                    // and the mark says so ahead of the boot's: it is the more particular wait, and
                    // the one with a way out. See [`App::restore_in_flight`].
                    None if mark == QUEUED && restoring => QUEUED_BEHIND_RESTORE.to_string(),
                    // A prompt typed while the daemon boots runs once it has started
                    //: nothing takes it before the worker runs.
                    None if booting && mark == QUEUED => QUEUED_UNTIL_STARTED.to_string(),
                    None if let Some((name, _)) =
                        self.skill_echoes.iter().find(|(_, w)| w == key) =>
                    {
                        format!("queued: {name}")
                    }
                    None if mark == QUEUED && self.after_turn.iter().any(|q| q == key) => {
                        crate::app::AFTER_TURN.to_string()
                    }
                    None => queued_behind(mark, filling_now.as_deref()),
                };
                // The split, at the one place the fact is known. A remainder has a row
                // drawing its head, so the rest of it belongs under that row; an entry nothing has
                // taken waits at the tail until the daemon does.
                let lines = queued_lines(&drawn, &cfg, &mark, open);
                let opens_turn =
                    claimed_by.is_some() || turn_prompt.as_deref().is_some_and(|t| t == key);
                if opens_turn {
                    taken.extend(lines);
                } else {
                    tail_echo.extend(lines);
                }
            }
            // The trailing blank is the air the landed row will have, so it goes if the block is
            // empty: a lone blank row above the pane is a row of nothing.
            if !taken.is_empty() {
                taken.push(String::new());
                segs.push(Seg::Owned(taken));
            }
        }

        // The call cards this frame draws, and the call each row belongs to - recorded here
        // and turned into window rows below, with every other `*_rows` record.
        let mut cards: Vec<(usize, String)> = Vec::new();
        if let Some(t) = turn
            && !parked
        {
            cards = push_turn_pane(
                &mut segs,
                t,
                &cfg,
                think,
                tool,
                raw,
                now_ms,
                self.diff_split,
                vis,
                superseded,
                lifted,
            );
        }

        // And the counts themselves, in a row of their own UNDER the air the reply ends with
        // ([`count_at_the_foot`]): the pane's trailing blank or the frame's blank under the history is
        // the air, and the counts are pushed after it. Drawing them here rather than in either source is
        // what makes ONE row of them: the walk's marker for a run of hidden rows and the pane's count are
        // the same thing to the frame. `reserve` is the row they stand in, and it is what forbids gluing
        // them to a line above - the counts start at their own row's left edge, the left edge of the
        // prose - at the cost of that one row when they first appear.
        // Recorded for `bottom::Mark` (the bill does not read it): this frame painted the counts in the
        // row it reserved, which is one row more than a frame that only kept the row.
        self.marker_drawn = self.foot_marker.is_some();
        if let Some(painted) = self.foot_marker.take() {
            if std::env::var("LETIBOT_MARKER_DEBUG").is_ok() {
                eprintln!("MARKER foot draws: {painted}");
            }
            count_at_the_foot(
                &mut segs,
                painted,
                cfg.width,
                activity_indent(cfg.width),
                reserve,
            );
        }

        // The un-taken words wait below the pane, and the leading blank is what keeps them from reading as the
        // last line of the working: nothing in the pane is an answer to words the daemon has not taken.
        if !parked && !tail_echo.is_empty() {
            segs.push(Seg::Owned(vec![String::new()]));
            segs.push(Seg::Owned(tail_echo));
        }

        // The daemon still starting, a named fill, a fold and a snapshot's announced rows are all drawn in the
        // status row now, not as rows here: each was a block at the foot of the conversation that changed height
        // as the operation went.

        // The wait, as a walking cat at the centre of the conversation: `attach` blocks on a `Hello` that carries
        // the whole snapshot, so on a big session there is a real wait with nothing to show, and the work is the
        // head's own rather than a program's.
        let waiting;
        if self.attaching {
            let elapsed = self.now_ms.saturating_sub(self.attach_started_ms);
            // The cat, its trail, the sentence, the clock - and the way out once it is late
            // (`ATTACH_IMPATIENT`): `rano::agent::screens::attaching`, which keeps the reasons
            // for each (the cat padded to its widest frame, alone on its row).
            let rows = row_strings(
                &rano::agent::screens::attaching(elapsed, room, cfg.width),
                cfg.palette(),
            );
            waiting = rows;
            segs.push(Seg::Borrowed(&waiting));
        }

        // Nothing has happened yet, and an empty screen with a status line is indistinguishable from a head that
        // attached to the wrong socket. Two cases are not this one: a head that has not been told yet has the cat
        // above, and a session whose store rows are still being restored says so.
        let opening;
        let restoring;
        if segs.iter().all(|s| s.len() == 0) && !self.attaching {
            match self.restoring {
                Some(n) => {
                    restoring = row_strings(
                        &rano::agent::screens::system_row(
                            "restore",
                            &format!(
                                "this session's {n} row(s) are in the store and have not been \
                                 loaded into this head yet — the daemon restores a session it does \
                                 not hold on its worker, so they arrive as it walks them (the \
                                 status row says how far it has got). Nothing is lost, and a \
                                 prompt typed now waits for the restore and runs on it."
                            ),
                            cfg.width,
                        ),
                        cfg.palette(),
                    );
                    segs.push(Seg::Borrowed(&restoring));
                }
                None => {
                    opening = row_strings(&rano::agent::screens::opening(), cfg.palette());
                    segs.push(Seg::Borrowed(&opening));
                }
            }
        }

        // A trailing separator is the MARGIN between the conversation and the status row, and it is
        // the one the layout has always had. The history keeps a blank under its last row and the frame
        // keeps another between itself and the live pane; counted, they were a band that grew with
        // whatever drew last, and 547d7025e trimmed the band away and took the margin with it. Keep
        // ONE, drop the rest - in every state, so the transcript's last row is always `room - 2`.
        //
        // The one exception is the run marker's row: the air a reply ends with is the blank ABOVE it and
        // the counts stand in a row of their own under that (`App::foot_marker`), with the margin under
        // them - so the counts' first appearance costs that one row and the air above never moves.
        let mut total: usize = segs.iter().map(Seg::len).sum();
        let drawn = total;
        let mut blanks = 0usize;
        while total > 0 && line_at_seg(&segs, total - 1).trim().is_empty() {
            total -= 1;
            blanks += 1;
        }
        if reserve {
            // The marker's row, when it is a blank in this frame, and the margin under it.
            total += usize::from(blanks > 0) + 1;
        } else if total > 0 && total < drawn {
            total += 1;
        }
        self.body_len = total;
        // Clamped so the window stays full, not so the last line stays on screen: `total - 1` left a one-line
        // window at the top, and the banner below overwrites the last line, so the screen went blank.
        if let Some(held) = anchor.as_ref() {
            let span = spans.iter().find(|sp| {
                items.get(sp.row).map(|i| i.item_id.as_str()) == Some(held.item_id.as_str())
            });
            match span {
                Some(span) => {
                    let top = (span.at + held.into).min(total.saturating_sub(1));
                    let end = (top + room.max(1)).min(total);
                    *scroll = total.saturating_sub(end);
                    // The state is not changed here, even when `scroll` lands at 0: a shorter transcript can put a
                    // held row near the end, and clearing the hold there would return the reader to following on a
                    // frame nobody asked for.
                }
                // The row is not on the screen. Its handling is above, before the frame
                // borrowed the history - see `App::repair_anchor` - because saying so is a
                // note and a note is `&mut self`.
                None => {
                    // A carry in flight, and the count must not be asked: the reader's row is named but has no body
                    // yet, and `scroll` was measured against the transcript this one replaced, so every body that
                    // lands moves `total` under it.
                    if let Some(line) = carrying {
                        *scroll = total.saturating_sub((line + room.max(1)).min(total));
                    }
                    // And with no carry pending the count is what is left. Reaching here means the row went away
                    // between the check above and this line, which cannot happen; the count is the honest fallback.
                }
            }
        }
        *scroll = (*scroll).min(total.saturating_sub(room.max(1)));
        // The borrow ends HERE and not later: everything below reads `self` again, and the
        // window arithmetic is the last thing that wants the field itself.
        let scrolled = *scroll;
        let end = total.saturating_sub(scrolled);
        let start = end.saturating_sub(room);
        // What the last frame drew, for the key handler between frames - the same rule
        // `dec_content_room` follows for the decision card. The key handler has to answer
        // *where is the reader looking* and the only honest source is the glass.
        self.view_top = start;
        self.view_room = room;
        // The borrow is over - nothing below reads `segs` - so what follows is the head's
        // own state rather than the frame's.
        let mut out = take_window(&segs, start, end);
        // Which of these rows are about a file, for a click to open (see `file_rows`). Only
        // the history's own lines are rows of the conversation with a span behind them - the
        // live pane and the tail below them are not - so the map stops where `hist_lines` does.
        self.file_rows = self.file_rows_in(start, end);
        // And which of them are lines of the open payload window, for a click to take the
        // reader there (see `payload_rows`) - the same walk over the same spans, so the line a
        // click names is the line the frame drew.
        self.payload_rows = self.payload_rows_in(start, end);
        // And which are a job's completion notice, for a click to open whole (see
        // `notice_rows`) - the same walk, the same window.
        self.notice_rows = self.notice_rows_in(start, end);
        // And which of them are a finished subagent's line, for a click to go to that child
        // (`task_rows`) - the same walk, and the ids it carries are the drawing's own.
        let tasks = self.task_rows_in(start, end);
        self.task_switches = tasks.iter().map(|(_, s)| s.clone()).collect();
        self.task_rows = tasks
            .iter()
            .enumerate()
            .map(|(k, (y, _))| (*y, k))
            .collect();
        // And which are a red target's warning, drawn as one line (`red_card`).
        self.card_rows = self.card_rows_in(start, end);
        // And which of them are rows of a call the turn is still drawing: the live pane's cards, keyed by the
        // CALL and not by their text, which changes as the call goes from `Running` to `Finished`. See
        // [`App::call_rows`].
        self.call_rows = cards
            .into_iter()
            .filter(|(line, _)| *line >= start && *line < end)
            .map(|(line, id)| (line - start, id))
            .collect();
        // And the clauses of the run markers, for a click to open that kind (`runclick`).
        self.marker_rows = self.marker_rows_in(start, end);
        // And which are a background run's line, for a click to open or fold that run
        // (`app::background`).
        self.background_rows = self.background_rows_in(start, end);
        // And which of them are a picture's thumbnail rows, for a click - or Enter - to open
        // the picture larger (`app::pictures`). Read off the same window and the same spans, so the
        // row a click lands on is the row the frame drew the picture in.
        let pictures = self.picture_rows_in(start, end);
        self.picture_refs = pictures.iter().map(|(_, p)| p.clone()).collect();
        self.picture_rows = pictures
            .iter()
            .enumerate()
            .map(|(k, (y, _))| (*y, k))
            .collect();
        // And which of them are a markdown card's rows, for a click to open the document whole
        // (`app::preview`). The record of where each card was drawn is the drawing side's; this is
        // the same spans read back, so the row a click lands on is the row the frame drew.
        let documents = self.document_rows_in(start, end);
        self.document_refs = documents.iter().map(|(_, id)| id.clone()).collect();
        self.document_rows = documents
            .iter()
            .enumerate()
            .map(|(k, (y, _))| (*y, k))
            .collect();
        // And which of them are a mermaid card's rows, for a click or Enter to open the raw
        // source (`app::mermaid`): the same spans read back, the same row a click lands on.
        let mermaids = self.mermaid_rows_in(start, end);
        self.mermaid_refs = mermaids.iter().map(|(_, k)| k.clone()).collect();
        self.mermaid_rows = mermaids
            .iter()
            .enumerate()
            .map(|(k, (y, _))| (*y, k))
            .collect();
        // And which of them are a proposal card's rows, for a click or Enter to focus the card
        // (`app::proposal`).
        let proposals = self.proposal_rows_in(start, end);
        self.proposal_refs = proposals.iter().map(|(_, k)| k.clone()).collect();
        self.proposal_rows = proposals
            .iter()
            .enumerate()
            .map(|(k, (y, _))| (*y, k))
            .collect();
        // And which of them are a model or video card's rows, for a click or Enter to open the
        // viewer (`app::media`): the same spans read back, the same row a click lands on.
        let medias = self.media_rows_in(start, end);
        self.media_refs = medias.iter().map(|(_, k)| k.clone()).collect();
        self.media_rows = medias
            .iter()
            .enumerate()
            .map(|(k, (y, _))| (*y, k))
            .collect();
        // And the clause that says a call's whole text is somewhere other than its header - a child's
        // brief, a message sent to a child. The predicate is the drawing's own (`call_brief`), asked of
        // the same row, so a clause cannot be drawn with no door and a door cannot stand on a row that
        // carries no clause.
        self.brief_rows = self.brief_rows_in(start, end);
        // And the live pane's own marker - the turn in flight is drawn below the history, so
        // its clauses are read off this frame's rows (`live_marker_rows`).
        let live = self.live_marker_rows(start, &out);
        self.marker_rows.extend(live);
        // The disclosure is about the hold and not about a number: `scroll > 0` ties the sentence to a derived
        // count, so a hold whose row sits near the end of a shortened transcript has none and the reader is left
        // holding a viewport with nothing saying so.
        if !self.following()
            && out.len() > 2
            && let Some(pin) = self.pinned_prompt(start)
        {
            out[0] = pin;
            self.file_rows.retain(|(r, _)| *r != 0);
            self.notice_rows.retain(|(r, _)| *r != 0);
            self.task_rows.retain(|(r, _)| *r != 0);
            self.card_rows.retain(|(r, _)| *r != 0);
            self.call_rows.retain(|(r, _)| *r != 0);
            self.marker_rows.retain(|m| m.y != 0);
            self.background_rows.retain(|(r, _)| *r != 0);
            self.picture_rows.retain(|(r, _)| *r != 0);
            self.document_rows.retain(|(r, _)| *r != 0);
            self.mermaid_rows.retain(|(r, _)| *r != 0);
            self.proposal_rows.retain(|(r, _)| *r != 0);
            self.media_rows.retain(|(r, _)| *r != 0);
            self.brief_rows.retain(|(r, _)| *r != 0);
            self.payload_rows.retain(|(r, _)| *r != 0);
        }
        // A HELD view is drawn down to the status row: a hold whose rows end above the foot pads ABOVE
        // here, not below in the caller. A FOLLOWING conversation keeps the tree's own shape and is not
        // padded: it grows downward, so a short one sits at the top
        // (`a_conversation_shorter_than_the_pane_sits_at_its_top`). Neither mode gives a row up: the
        // margin is the content's own last line, so a held view and a following one end the
        // conversation on the same row, and the banner is a segment of the status row
        // (`App::with_hold_banner`).
        let pad = if self.following() {
            0
        } else {
            room.saturating_sub(out.len())
        };
        self.view_pad = pad;
        if pad > 0 {
            // The rows, and every map keyed by them, move down together - a click on a picture or a card
            // is measured against the row the frame DREW it on, not against the content's own offset.
            for (r, _) in self.file_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.notice_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.task_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.card_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.call_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.picture_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.document_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.mermaid_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.proposal_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.media_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.brief_rows.iter_mut() {
                *r += pad;
            }
            for (r, _) in self.payload_rows.iter_mut() {
                *r += pad;
            }
            for m in self.marker_rows.iter_mut() {
                m.y += pad;
            }
            for (r, _) in self.background_rows.iter_mut() {
                *r += pad;
            }
            out.splice(0..0, std::iter::repeat_n(String::new(), pad));
        }
        out
    }
}

impl App {
    /// The prompt of the turn at line `top` of the history, as one pinned row, or `None` when the prompt's own
    /// first line is still on screen. The turn is found from the row at the window's top by the span map,
    /// walking back to the nearest row the person wrote.
    pub(crate) fn pinned_prompt(&self, top: usize) -> Option<String> {
        let at_top = self.spans.iter().rev().find(|sp| sp.at <= top)?;
        let (row, it, text) = (0..=at_top.row).rev().find_map(|k| {
            let it = self.items.get(k)?;
            match it.item.as_ref()? {
                letibot_transcript::TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Operator,
                    parts,
                } => {
                    let text = parts
                        .iter()
                        .filter_map(|p| match p {
                            letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    Some((k, it, text))
                }
                _ => None,
            }
        })?;
        // Still on screen: its first line is at or below the window's top. A prompt with no
        // span at all is above the rows a tail frame rendered - off screen by definition.
        if self
            .spans
            .iter()
            .find(|sp| sp.row == row)
            .is_some_and(|sp| sp.at >= top)
        {
            return None;
        }
        let stamp = clock_time(it.ts);
        let stamp_w = visible_width(&stamp);
        let cols = self
            .cfg
            .width
            .max(20)
            .saturating_sub(2 + stamp_w + usize::from(!stamp.is_empty()))
            .max(8);
        let one = trim_to(&text.split_whitespace().collect::<Vec<_>>().join(" "), cols);
        user_block(&one, it.ts, &self.cfg).into_iter().next()
    }
}

/// A run of body lines: history is borrowed from the head's own buffer, the
/// live tail is owned and rebuilt. See [`App::screen`] for why this is not one
/// `Vec<String>`.
pub(crate) enum Seg<'a> {
    Borrowed(&'a [String]),
    Owned(Vec<String>),
}

impl Seg<'_> {
    pub(crate) fn len(&self) -> usize {
        match self {
            Seg::Borrowed(s) => s.len(),
            Seg::Owned(v) => v.len(),
        }
    }

    pub(crate) fn get(&self, i: usize) -> &str {
        match self {
            Seg::Borrowed(s) => &s[i],
            Seg::Owned(v) => &v[i],
        }
    }
}

/// Line `i` of the concatenation - the one reader of a line the window has not taken yet, so the
/// trim at the foot of the content asks the same table `take_window` draws from.
pub(crate) fn line_at_seg<'a>(segs: &'a [Seg<'a>], i: usize) -> &'a str {
    let mut base = 0usize;
    for s in segs {
        let n = s.len();
        if i < base + n {
            return s.get(i - base);
        }
        base += n;
    }
    ""
}

/// Lines `[start, end)` of the concatenation, and only those.
pub(crate) fn take_window(segs: &[Seg<'_>], start: usize, end: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(end.saturating_sub(start));
    let mut base = 0usize;
    for s in segs {
        let n = s.len();
        let lo = start.saturating_sub(base);
        if base + n > start && base < end {
            let hi = (end - base).min(n);
            for i in lo..hi {
                out.push(s.get(i).to_string());
            }
        }
        base += n;
        if base >= end {
            break;
        }
    }
    out
}

impl App {
    /// The turn's in-flight work, read before the walk's disjoint borrow: the destructure below leaves `turn`
    /// out, so this is the one place the walk can see it, and it must, since a call in flight is not a row and
    /// the counts have to carry it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn walk_history(
        &mut self,
        cfg: &RenderConfig,
        think: Fold,
        tool: Fold,
        raw: bool,
        newest_payload: &Option<String>,
        live: LiveWork,
        in_flight: &std::collections::HashSet<String>,
        turn_rows: &std::collections::HashSet<String>,
        boundary: Option<usize>,
    ) {
        // The stack the transcript's cards are asked of: built only when a layer ON DISK answers
        // `card_`, because the head's own facts and readers draw what the built-in layer draws and a
        // stack is a wasm compile per built-in. Asked before the destructure takes the head apart.
        self.note_card_layers();
        if self.card_layers_on() {
            let _ = self.plugin_host();
        }
        let App {
            hist_lines,
            hist_upto,
            hist_marks,
            note_upto,
            items,
            notes,
            call_targets,
            call_ms,
            call_edits,
            job_edits,
            call_decisions,
            hist_class,
            hist_first_class,
            hist_floor,
            hist_ceiling,
            walk_ahead,
            hist_renders,
            diff_split,
            payload_sel,
            payload_page,
            payload_max,
            screen_rows,
            bound_prompts,
            unconfirmed,
            spans,
            note_cards,
            visibility,
            lift,
            run_tools,
            background,
            background_open,
            dismissed,
            quiet,
            read_marks,
            sessions_host,
            ..
        } = self;
        let diff_split = *diff_split;
        // The cards layer, built here because the destructure below leaves `self` apart: a row's card
        // is asked of the SAME stack the picker asks, so a layer installed is a layer answering every
        // row of the conversation too. Borrowed per row - the ask is cached inside it by row id.
        let cards_host = sessions_host.borrow();
        let cards_host = cards_host.as_ref();
        // The runs and the ids, once per frame: the questions below are per row, and
        // re-deriving them from `items` per row makes a long hidden run quadratic.
        let runs = RunIndex::of(items, *visibility, bound_prompts, think, boundary);
        // The background runs, read off the index the frame built (`app::background`), and whether
        // this rung folds them at all: `loud` draws every notice row as it is.
        let bg: &crate::ui::transcript::background::BackgroundIndex = background;
        let bg_folded = !(*visibility).shows(crate::app::Show::System);
        // The run `ctrl-v` opens, computed once per frame: the seam names the chord only on the run it acts on,
        // and asking per row would be a scan of the transcript for every row drawn.
        let newest_run = newest_unseen_run(&runs, live);
        // Where the window ends. The ring's own end while it has rows let go, and the session's
        // end once the budget `release_below` set is buying the reader the next screen of them: a
        // walk to `items.len()` with nothing stopped it would be the whole session.
        let stop = if *walk_ahead == usize::MAX {
            (*hist_ceiling).unwrap_or(items.len())
        } else {
            items.len()
        }
        .min(items.len());
        // The lines this frame's walk has added, against the budget `release_below` set.
        let mut added = 0usize;
        loop {
            // A note with no seam in this window is stepped over, not drawn: either it happened before the
            // conversation this head holds, or its seam is below `hist_floor` and its row is above the window.
            while let Some((place, _)) = notes.get(*note_upto) {
                let gone = match place {
                    Placed::Before | Placed::Beside => true,
                    Placed::Seam(at) => *at < *hist_floor,
                };
                if !gone {
                    break;
                }
                *note_upto += 1;
            }
            let note_next = notes
                .get(*note_upto)
                .is_some_and(|(place, _)| matches!(place, Placed::Seam(at) if *at <= *hist_upto));
            if note_next {
                // A retired note contributes nothing, not its text and not the blank above it: the reading has
                // happened, and skipping the blank is what makes the wall go rather than become a column of gaps.
                if !crate::app::note_retired(dismissed, quiet, read_marks, &notes[*note_upto].1) {
                    // Every note but a pane's ending is a card's one line, and a click opens it
                    // whole: where it is, kept for the click map, with the card's own title.
                    let n = &notes[*note_upto].1;
                    let lines = note_lines(cfg, n);
                    let popup = note_card(n).map(|(card, text, _)| (text, (card.title, card.role)));
                    if !hist_lines.is_empty() {
                        hist_lines.push(String::new());
                    }
                    if let Some((text, title)) = popup {
                        note_cards.push(crate::app::diff_popup::NoteCard {
                            at: hist_lines.len(),
                            lines: lines.len(),
                            text,
                            title,
                            code: match n {
                                crate::app::Note::Warned(w) => Some(w.code.clone()),
                                _ => None,
                            },
                        });
                    }
                    hist_lines.extend(lines);
                    *hist_class = Some(RowClass::Other);
                }
                *note_upto += 1;
            // `hist_upto` is "every row at or below this index is accounted for": a tail walk sets it to the row
            // count, so this does nothing until a new row arrives at the end, which is the point. In tail mode there
            // are no marks, since they are indexed by absolute row and the walk never passes the skipped ones.
            } else if *hist_upto < items.len()
                && *hist_upto >= *hist_floor
                && items[*hist_upto].kind == "assistant"
                && items[*hist_upto].item.is_none()
                && in_flight.contains(&items[*hist_upto].item_id)
            {
                break;
            } else if *hist_upto < stop && *hist_upto >= *hist_floor {
                // Where the walk stands before this row, so a later "from row k on" comes back to exactly here.
                // Recorded for every row including one that renders to nothing, since the marks are indexed by row
                // and a gap would misalign every mark after it.
                if hist_marks.len() == *hist_upto {
                    hist_marks.push(HistMark {
                        lines: hist_lines.len(),
                        note_upto: *note_upto,
                        class: *hist_class,
                    });
                }
                // An assistant row carries the arguments for the calls it proposed, and the result rows after it
                // want the same label. Learning them here, in transcript order, is what lets a head that attached
                // after a turn say which file was read.
                let mut answered: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                if let Some(TranscriptItem::Assistant { tool_calls, .. }) =
                    items[*hist_upto].item.as_ref()
                {
                    call_targets.clear();
                    for c in tool_calls {
                        call_targets.insert(
                            c.id.clone(),
                            letibot_sessionlog::display_target(&c.arguments),
                        );
                    }
                    answered = round_results(items, *hist_upto);
                }
                *hist_renders += 1;
                // The run this row belongs to, and whether it is the open one: a row inside the open run draws
                // itself and the run's marker must not also be drawn, while a closed run's first row draws the
                // marker and the rows under it draw nothing.
                let reserve = reserved_for_run(
                    items,
                    &runs,
                    live,
                    cfg,
                    *hist_upto,
                    newest_run == Some(*hist_upto + 1),
                );
                let row_cfg = match reserve {
                    Some(room) => RenderConfig {
                        width: cfg.width.saturating_sub(room).max(20),
                        ..cfg.clone()
                    },
                    None => cfg.clone(),
                };
                let open_run = run_open_at(&runs, live, payload_sel.as_deref(), *hist_upto);
                // The marker is drawn whether the run is open or not: an open run's marker is the header of the
                // rows it lifted, its clauses are the toggle that puts it back, and the hint bar names the key.
                let unseen = unseen_run_at(&runs, live, *hist_upto);
                // A row of an OPEN run draws itself under that header, and a row the click's
                // kind skips draws nothing (that is what `run_skips` is for). A CLOSED run's rows
                // are not lexed at all, which is the whole point of the marker.
                let skipped =
                    open_run && crate::app::runclick::run_skips(*lift, &items[*hist_upto]);
                let (body_class, body) = if (open_run || unseen.is_none()) && !skipped {
                    // This row's cards, asked of the layer once and kept by the row's id.
                    let cards = Cards::row(cards_host, &items[*hist_upto]);
                    // The rows this row's call asked for, when it refused its own argument (R457).
                    // Empty unless the row is a call that did not succeed with a list of rows above it.
                    let asked = crate::ui::transcript::tool_result::rows_asked(items, *hist_upto);
                    // And the whole of its call when the header cannot show it: the clause under a
                    // `task` row, whose last line the click pass claims (`App::brief_rows_in`).
                    let call_brief =
                        crate::ui::transcript::tool_result::call_brief(items, *hist_upto);
                    item_lines(
                        &items[*hist_upto],
                        &ItemCtx {
                            cards: &cards,
                            pdf: &self.pdf,
                            preview: &self.preview,
                            mermaid: &self.mermaid,
                            proposals: &self.proposals,
                            media: &self.media_cards,
                            cfg: &row_cfg,
                            pending: &self.pending_rows,
                            think: if open_run {
                                crate::app::runclick::run_think(*lift, think)
                            } else {
                                think
                            },
                            tools: if open_run { *run_tools } else { tool },
                            raw,
                            targets: call_targets,
                            asked: &asked,
                            call_brief: call_brief.as_ref(),
                            answered: &answered,
                            subagents: &self.subagents,
                            job_tails: &self.job_tails,
                            drawn_live: in_flight.contains(items[*hist_upto].item_id.as_str()),
                            elapsed_ms: call_ms.get(&items[*hist_upto].item_id).copied(),
                            edits: call_edits
                                .get(&items[*hist_upto].item_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]),
                            job_edits,
                            decision: call_decisions.get(&items[*hist_upto].item_id),
                            workspace: &self.wiring.workspace,
                            bound: bound_prompts
                                .get(&items[*hist_upto].item_id)
                                .map(String::as_str),
                            // A bound row is being drawn, so its mark is never `queued`: see [`echo_mark`]. This
                            // was the same `_ => QUEUED` as its sibling walk, and it is the one that drew the
                            // person's own line as still waiting.
                            echo_mark: bound_prompts
                                .get(&items[*hist_upto].item_id)
                                .map(String::as_str)
                                .map(|t| echo_mark(unconfirmed, t, true))
                                .unwrap_or(QUEUED),
                            // An open run lifts the rung for its own rows, which is what "it opens" means: the
                            // reader sees the rows the rung was hiding with their own headlines and diffs,
                            // rather than a second rendering of them.
                            vis: if open_run {
                                Visibility::lifted()
                            } else {
                                *visibility
                            },
                            diff_split,
                            // Rebuilt per row inside the walk, so it cannot be hoisted out of this borrow: it
                            // reads two fields the walk is holding. Closed for an open run, since that run is
                            // being read whole.
                            payload_view: if open_run {
                                None
                            } else {
                                payload_sel
                                    .as_deref()
                                    .filter(|id| !id.is_empty())
                                    .map(|id| (id, *payload_page))
                            },
                            payload_newest: newest_payload.as_deref(),
                            payload_max: Some(payload_max),
                            window_rows: screen_rows.saturating_sub(WINDOW_CHROME),
                            replied_to: question_before(items, *hist_upto).as_deref(),
                        },
                    )
                } else {
                    (RowClass::Other, Vec::new())
                };
                // A background run (`ui::transcript::background`): its first row draws the line, and
                // while the run is folded the rows under it - a hidden tool stretch's marker among
                // them - draw nothing; open, the line stays as the rows' header.
                let bg_run = bg_folded.then(|| bg.at(*hist_upto)).flatten();
                let bg_open =
                    bg_run.is_some_and(|run| background_open.contains(&items[run.start].item_id));
                let (class, rows) = match bg_run {
                    Some(run) if run.start == *hist_upto => {
                        let mut rows = vec![crate::ui::transcript::background::line(
                            run,
                            bg_open,
                            items[run.start].ts,
                            &row_cfg,
                        )];
                        if bg_open {
                            rows.extend(body);
                        }
                        (RowClass::Other, rows)
                    }
                    Some(_) if !bg_open => (RowClass::Other, Vec::new()),
                    _ => match unseen {
                        // A compaction note stands for this run (`fold_summary_row`): no line of its own, closed or
                        // open - the note is the toggle - and the foot owes it nothing.
                        Some((start, end))
                            if start == *hist_upto
                                && fold_summary_row(
                                    items,
                                    notes,
                                    *visibility,
                                    |n| !crate::app::note_retired(dismissed, quiet, read_marks, n),
                                    start,
                                    end,
                                )
                                .is_some() =>
                        {
                            self.foot_run = None;
                            (body_class, body)
                        }
                        Some((start, end)) if start == *hist_upto => {
                            // See the backward walk's note: the run holding the turn's
                            // NEWEST row, which is the one the in-flight work continues.
                            let live_here = newest_run == Some(start)
                                && !self.drawn_after_rows
                                && run_carries_live(items, turn_rows, start, end, boundary);
                            let marker = hidden_run_marker(
                                items,
                                start,
                                end,
                                *visibility,
                                cfg,
                                newest_run == Some(start),
                                MarkerFacts::of(live, newest_run),
                                live_here,
                                think,
                            );
                            // The marker is a row of its own with one blank line on each side, whatever
                            // precedes or follows it. NEVER at the foot, where the frame keeps a row of its
                            // own for the counts.
                            let painted = marker.painted(cfg);
                            // Is this run the conversation's FOOT - nothing drawn under it, at the rung that
                            // hides the working? Then its marker's row is the air the reply ends with, which
                            // the frame keeps whether or not the marker is drawn (`App::marker_row`), and no
                            // line is written here: a line is a line the frame did not have, and it moved every
                            // row above it - the operator's `[ ]` block lifted by a tool call. The row is the
                            // frame's for a run of hidden ROWS too, with no reply streaming.
                            let at_the_foot = self.marker_row
                            // A reply or prompt drawn after the rows came AFTER this run, so it is drawn above it.
                            && !self.drawn_after_rows
                            // An OPEN run's marker is the header of the rows it lifted, and it is drawn
                            // in place: the frame's air would put the counts UNDER the rows they open.
                            && !open_run
                            && end == items.len()
                            && hist_ceiling.is_none()
                            && self.items_below == 0;
                            if at_the_foot {
                                self.foot_run = Some(start);
                            }
                            // A row announced with no body yet counts nothing, and `[]` says nothing.
                            let says_nothing = marker.counts.clauses().is_empty();
                            if at_the_foot {
                                (body_class, body)
                            } else if says_nothing && !open_run {
                                self.foot_run = None;
                                (body_class, body)
                            } else {
                                // A line of its own: it is not the foot's, so the foot stops owing it.
                                self.foot_run = None;
                                let mut rows = vec![painted];
                                rows.extend(body);
                                (RowClass::Marker, rows)
                            }
                        }
                        // A row of an open run - its header was drawn at the run's first row - and
                        // a row of a closed one, which draws nothing.
                        Some(_) => (body_class, body),
                        None => (body_class, body),
                    },
                };
                let before = hist_lines.len();
                // A row that rendered nothing gets no separator either: a tool-calling round's assistant row has
                // no visible text and its calls are drawn by their own result rows, and paying two blanks for it
                // puts a hole in the transcript.
                if !rows.iter().all(|l| l.trim().is_empty()) {
                    if !hist_lines.is_empty() && gap_before(*hist_class, class) {
                        hist_lines.push(String::new());
                    }
                    if hist_first_class.is_none() {
                        *hist_first_class = Some(class);
                    }
                    // And where this row's lines begin. Recorded here rather
                    // than derived later, because a separator's blank line belongs to no
                    // row and only this walk knows it pushed one.
                    spans.push(Span {
                        row: *hist_upto,
                        at: hist_lines.len(),
                        lines: rows.len(),
                        class,
                    });
                    hist_lines.extend(rows);
                    *hist_class = Some(class);
                }
                *hist_upto += 1;
                added += hist_lines.len() - before;
                if added >= *walk_ahead && *hist_upto < items.len() {
                    // The window ends here. The rows below are held and not drawn until the reader
                    // comes down to them: this frame's budget is a screen, not the session.
                    *hist_ceiling = Some(*hist_upto);
                    break;
                }
            } else {
                break;
            }
        }
        // The buffer reaches the session's end, so nothing is being held back below it.
        if *hist_upto == items.len() {
            *hist_ceiling = None;
        }
    }
}
