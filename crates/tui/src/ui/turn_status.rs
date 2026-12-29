//! The turn's status row: what the model is doing - green while it goes, yellow when slow.

use crate::app::events::FirstByteWait;
use crate::app::*;
use crate::ui::render::{row, trim_to, visible_width};
use crate::ui::transcript::notice_card::tokens;
use letibot_sessionlog::activity::Waiting;
use rano::agent::turn_status::{Prefill, SLOW_AFTER_MS, TurnStatus};
use rano::render::{Line, Role, Span};

/// The fewest columns a transient is cut to before the status row drops it instead: below
/// this a cut sentence is an ellipsis with a word in front of it, which says nothing.
pub(crate) const TRANSIENT_MIN: usize = 12;

/// The door's own wait, as the row shows it: `Queued` wins whenever the door has named a depth.
enum DoorWait<'a> {
    Queued {
        queued: u64,
        door: &'a str,
        place: Option<&'a letibot_sessionlog::DoorPlace>,
    },
    Waiting(&'a FirstByteWait),
}

impl App {
    /// The turn's status, inlaid in the composer's bottom border: spinner, phase, and how much
    /// once anything arrived. `Prefill`'s `processed` INCLUDES `cache`, so the fraction is
    /// `processed / total` and the work `processed - cache`. Spinner and clock run on `now_ms`.
    #[cfg(test)]
    pub(crate) fn turn_status(&self, w: usize) -> String {
        row(&self.turn_line(w), self.cfg.palette())
    }

    /// [`App::turn_status`] as a [`Line`], so [`App::status_row`] can add to it before painting.
    pub(crate) fn turn_line(&self, w: usize) -> Line {
        // A self-hosted door the turn is waiting for. The row names the model and how long
        // the wait has held, in place of `Responding` - nothing is being answered.
        if let Some((model, since)) = self.waiting_provider.as_ref() {
            let held = self.now_ms.saturating_sub(*since);
            let tone = if held > SLOW_AFTER_MS {
                Role::Pending
            } else {
                Role::Success
            };
            let mut line = Line::new(vec![
                Span::role(rano::agent::text::spinner(self.now_ms).to_string(), tone),
                Span::raw(" "),
            ]);
            line.spans.push(Span::role(
                format!("waiting for {model} to come back · {}", span(held)),
                tone,
            ));
            let line = rano::render::text::truncate_owned(line, w);
            return self.usage_first(line, w);
        }
        let t = match self.turn.as_ref() {
            Some(t) if self.turn_busy() => t,
            // A turn's first round has no pane until it is sent, and it may wait for a seat first.
            _ if let Some((said, since)) = self.seat_wait.as_ref() => {
                let held = self.now_ms.saturating_sub(*since);
                return self.usage_first(seat_wait_line(said, held, None, self.now_ms, w), w);
            }
            // No turn running, but the session is not idle either: it waits on a job, a
            // settlement, a monitor or a person. The row is reserved whether or not a turn runs,
            // so this takes no line from the conversation.
            _ => return self.activity_line(w),
        };
        // A card this session's turn asked is the turn's wait: nothing generates until it is answered.
        if let Some(asked) = self.blocking_card_since() {
            let mut said = "waiting on you · the card above".to_string();
            if asked != 0 && self.now_ms >= asked {
                said.push_str(&format!(" · {}", span(self.now_ms - asked)));
            }
            let line = Line::new(vec![Span::role(said, Role::Pending)]);
            let line = rano::render::text::truncate_owned(line, w);
            return self.usage_first(line, w);
        }
        // A prefill is the one phase whose row is not rano's: the rate a reader needs is the last few
        // seconds', and the wait before the first frame is a number of its own. The spinner, the tone
        // and the cut around the segment are the row's as they were.
        // A fold is the turn's work while it runs, and the progress after this row names it: the
        // phase words would say `Responding` beside `Compacting`.
        let folding = self.compacting.is_some() || self.compaction_pending.is_some();
        let waiting_on = (!folding).then(|| self.blocking_call()).flatten();
        let door_wait = self.door_wait(t);
        // The wait has its own clock: an event about it (a queue depth, a warning, a fill) resets
        // `last_event_at` but not how long the door has held this prompt.
        let wait_since = match &door_wait {
            Some(DoorWait::Waiting(wait)) => Some(wait.since_ms),
            Some(DoorWait::Queued { .. }) => self
                .first_byte
                .as_ref()
                .map(|wait| wait.since_ms)
                .or_else(|| (t.started_ms != 0).then_some(t.started_ms)),
            None => None,
        };
        let slow = match wait_since {
            Some(since) => self.now_ms.saturating_sub(since) > SLOW_AFTER_MS,
            None => self.turn_slow(),
        };
        let status = TurnStatus {
            busy: true,
            // `started_ms == 0` means the turn came out of a snapshot, which has no timestamps:
            // the row says it started before this head attached rather than a number nobody took.
            elapsed_ms: (t.started_ms != 0).then(|| self.now_ms.saturating_sub(t.started_ms)),
            prefill: t.progress.as_ref().map(|pp| Prefill {
                total: pp.total,
                cache: pp.cache,
                processed: pp.processed,
                time_ms: pp.time_ms,
            }),
            now_ms: self.now_ms,
            slow,
        };
        let mut line = match status
            .prefill
            .filter(|p| p.total > 0 && p.processed < p.total && !folding)
        {
            Some(p) => {
                let tone = if status.slow {
                    Role::Pending
                } else {
                    Role::Success
                };
                let mut l = Line::new(vec![
                    Span::role(rano::agent::text::spinner(self.now_ms).to_string(), tone),
                    Span::raw(" "),
                ]);
                l.spans.extend(
                    if t.prefill_estimated {
                        crate::ui::prefill::estimated(&p, w.saturating_sub(6), status.elapsed_ms)
                    } else {
                        crate::ui::prefill::line(
                            &p,
                            &t.prefill,
                            w.saturating_sub(6),
                            status.elapsed_ms,
                        )
                    }
                    .spans,
                );
                rano::render::text::truncate_owned(l, w)
            }
            None if folding => Line::new(vec![Span::role(
                rano::agent::text::spinner(self.now_ms).to_string(),
                if status.slow {
                    Role::Pending
                } else {
                    Role::Success
                },
            )]),
            None => match waiting_on {
                Some(c) => self.call_wait_line(c, &status, w),
                // The door's wait: queued when known, else waiting for its first byte. Not
                // `Responding`, which tells a person nothing over a long cold prefill.
                None => match (self.live_retry(), door_wait) {
                    (Some(r), _) => retry_line(r, self.first_byte.as_ref(), self.now_ms, w),
                    (None, door_wait) => match door_wait {
                        Some(DoorWait::Queued {
                            queued,
                            door,
                            place,
                        }) => queued_line(
                            queued,
                            door,
                            place,
                            self.first_byte.as_ref(),
                            status.elapsed_ms,
                            self.now_ms,
                            w,
                            status.slow,
                        ),
                        Some(DoorWait::Waiting(wait)) => {
                            first_byte_line(wait, self.now_ms, w, status.slow)
                        }
                        None if t.generated_tokens > 0 && t.gen_started_ms != 0 => {
                            generating_line(t, &status, w)
                        }
                        // Nothing is out yet because the server has no free seat: said, with its clock,
                        // so the wait does not read as a hang.
                        None if self.seat_wait.is_some() && t.text.raw().is_empty() => {
                            let (said, since) = self.seat_wait.as_ref().expect("checked");
                            seat_wait_line(
                                said,
                                self.now_ms.saturating_sub(*since),
                                status.elapsed_ms,
                                status.now_ms,
                                w,
                            )
                        }
                        None if thinking(t) => thinking_line(t, &status, w),
                        None => status.line(w),
                    },
                },
            },
        };
        // What this turn is holding, and a switch waiting for it to end - the two facts about
        // NOW that are neither the phase nor the progress. Joined into ONE faint span so a narrow
        // row cuts the last word rather than losing a whole segment's separator.
        let spans = line.spans.len();
        // The switch first: it is the one the reader is waiting on, and a narrow row cuts the end.
        let mut extra: Vec<String> = Vec::new();
        if let Some(pending) = self.pending_line().or_else(|| self.pending_fallback()) {
            extra.push(pending);
        }
        if self.reseat_at_compaction {
            extra.push("reseat at next compaction".into());
        }
        if let Some(held) = self.held_label() {
            extra.push(held);
        }
        if !extra.is_empty() {
            line.spans.push(rano::render::Span::role(
                format!(" · {}", extra.join(" · ")),
                Role::Faint,
            ));
        }
        if line.spans.len() > spans {
            line = rano::render::text::truncate_owned(line, w);
        }
        self.usage_first(line, w)
    }

    /// The plan's usage at column 0, then `rest`, led by the hold banner ([`App::with_hold_banner`]:
    /// the one door both of this row's shapes take). The figure stays put while the spinner and the
    /// clock change width, and a narrow row cuts `rest` before it.
    fn usage_first(&self, rest: Line, w: usize) -> Line {
        let rest = self.with_hold_banner(rest);
        let Some((_, used)) = self.plan_usage() else {
            return rano::render::text::truncate_owned(rest, w);
        };
        let mut line = Line::new(vec![Span::role(used, self.plan_usage_role())]);
        let room = w.saturating_sub(line.width() + 3);
        if rest.width() > 0 && room > 0 {
            line.spans.push(Span::role(" · ", Role::Faint));
            line.spans
                .extend(rano::render::text::truncate_owned(rest, room).spans);
        }
        rano::render::text::truncate_owned(line, w)
    }

    /// The hold banner, leading the row, or `rest` untouched while the reader follows the tail. It
    /// leads because it is the one fact that explains the screen - nothing else says the conversation
    /// stopped moving because a PERSON stopped it, and no other row carries the way out.
    ///
    /// It is a SEGMENT of this row and not a row of the body: a body row cost the conversation its last
    /// row, so the same transcript ended one row higher held than followed.
    fn with_hold_banner(&self, rest: Line) -> Line {
        let Some(behind) = self.held_behind() else {
            return rest;
        };
        // A hold with nothing below it is still the reader's - the whole conversation fits, or
        // a find put the last row on the screen - and the next row to arrive will wait behind it.
        // Said that way, and no longer than the count it replaces: `0 line(s) below` read as a
        // banner about nothing (the sweep's tui-28), and a longer banner pushed the status row's
        // other facts off the line.
        let said = match behind {
            0 => "holding your place · at the bottom · ↓ or esc follows again".to_string(),
            n => format!("holding your place · {n} line(s) below · ↓ or esc follows again"),
        };
        let mut line = Line::new(vec![Span::role(said, Role::Pending)]);
        if rest.width() > 0 {
            line.spans.push(Span::role(" · ", Role::Faint));
            line.spans.extend(rest.spans);
        }
        line
    }

    /// The lines below a held window, as the last frame drew it: `None` while the reader follows.
    /// Read off the frame's own fields rather than recomputed, because a second copy of the window's
    /// arithmetic is a count that can disagree with the screen it is describing.
    pub(crate) fn held_behind(&self) -> Option<usize> {
        if self.following() {
            return None;
        }
        Some(
            self.body_len
                .saturating_sub(self.view_top.saturating_add(self.view_room)),
        )
    }

    /// The switch waiting for its moment, in the head's own short words - the daemon's row names the
    /// target and the moment - with the two shortcuts the line offers while a moment they can move
    /// is still ahead. A daemon older than the row has its sentence drawn verbatim.
    pub(crate) fn pending_line(&self) -> Option<String> {
        let (target, when) = self.model_pending_when()?;
        let mut said = match when {
            PendingWhen::TurnEnd => format!("switching to {target} at turn end"),
            PendingWhen::NextRound => format!("switching to {target} next round"),
            PendingWhen::Now => {
                format!("switching to {target} now: the call in flight is cancelled")
            }
            // Longer than its siblings, and said in full: the moment is not one of the two a reader
            // can move, and "at a fold" would read as a turn.
            PendingWhen::OnCompaction => {
                format!("switching to {target} when this session next compacts")
            }
        };
        let shortcuts = self.model_shortcuts();
        if !shortcuts.is_empty() {
            said.push_str(" · ");
            said.push_str(
                &shortcuts
                    .iter()
                    .map(|w| w.word())
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        }
        Some(said)
    }

    /// A daemon older than the `models.pending` row: its own sentence, verbatim, and no shortcuts.
    pub(crate) fn pending_fallback(&self) -> Option<String> {
        self.model_pending_when()
            .is_none()
            .then(|| self.model_pending.clone())
            .flatten()
    }

    /// What this session is waiting on, one muted line - `waiting on: job j8032 · monitor ci`.
    ///
    /// The daemon's own list, for a session whose turn ended but which will act again on its own because a job it depends on still runs.
    /// Only when no turn is running, since the turn's row owns the slot. Empty for a quiet session or a daemon older than protocol 52.
    ///
    /// Session ids are not names a person can use, and three push the monitor off a narrow screen, so [`App::waiting_words`] names a child
    /// as the subagents pane does and counts a kind that repeats.
    fn activity_line(&self, w: usize) -> Line {
        let mut text = self.waiting_words();
        // A switch waiting for a turn reads here too, for the one idle case: a head that
        // attached mid-turn folds `model_switch_pending` out of the replayed log. Same state,
        // same words, whichever line has the room. The shortcuts ride it on both.
        if let Some(pending) = self.pending_line().or_else(|| self.pending_fallback()) {
            if text.is_empty() {
                text = pending;
            } else {
                text = format!("{text} · {pending}");
            }
        }
        if self.reseat_at_compaction {
            if text.is_empty() {
                text = "reseat at next compaction".into();
            } else {
                text = format!("{text} · reseat at next compaction");
            }
        }
        let mut line = Line::default();
        if !text.is_empty() {
            line.spans.push(Span::role(text, Role::Faint));
        }
        self.usage_first(line, w)
    }

    /// The daemon's list in a person's words: the whole of [`App::activity_line`]'s text and the
    /// one place a [`Waiting`] is spelled. A child is named by its slug, not its id, and a kind
    /// that repeats is counted - the order stays the daemon's (`Waiting::rank`).
    ///
    /// `pub(crate)` for the status row's own hit map (`ui::screen` records the drawn text as a
    /// `Target::WaitingMonitor` door): the rectangle has to be the same string this drew.
    pub(crate) fn waiting_words(&self) -> String {
        // A restore is the wait, and the row says so rather than `delivery`: nobody could tell a slow
        // restore from a stuck delivery. Named here until the bar carries it - a fill under
        // `MIN_FILLING` draws none, and a row that stood down for one would be blank.
        let restore = self.restore_in_flight();
        let bar_draws_it = self
            .restore_filling()
            .is_some_and(|(_, total)| total >= crate::ui::loading::MIN_FILLING);
        if let Some((done, total)) = restore.filter(|_| !bar_draws_it) {
            return self.restoring_words(done, total);
        }
        // While a card is up it says its own ask, and the delivery behind it, better than this line.
        let card_up = !self.open.is_empty();
        // A parked turn's own line says the park, in local time; the daemon's words are UTC.
        let parked = self.turn_parked();
        let shown = |w: &&Waiting| match w {
            // A delivery owed behind a restore is the restore, and the row says that instead.
            Waiting::Delivery => !card_up && restore.is_none(),
            Waiting::Limit(_) => !parked,
            Waiting::Ask(id) => !self.open.iter().any(|d| &d.req_id == id),
            _ => true,
        };
        let list: Vec<Waiting> = self
            .activity
            .waiting_on()
            .iter()
            .filter(shown)
            .cloned()
            .collect();
        let list = list.as_slice();
        if list.is_empty() {
            return String::new();
        }
        // A limit alone is its own sentence - `paused until 21:02:27 UTC` - and `waiting on:` in
        // front of it would read as if the session were waiting for the limit rather than held by it.
        if let [Waiting::Limit(words)] = list {
            return words.clone();
        }
        // Grouped by KIND in first-seen order, which is the daemon's order - a run of one kind is
        // what the count is about, and a `Waiting` the daemon sent out of order still groups.
        let mut groups: Vec<(&'static str, Vec<&Waiting>)> = Vec::new();
        for w in list {
            match groups.iter_mut().find(|(k, _)| *k == w.kind()) {
                Some((_, group)) => group.push(w),
                None => groups.push((w.kind(), vec![w])),
            }
        }
        let parts: Vec<String> = groups
            .iter()
            .map(|(_, group)| match group.as_slice() {
                [one] => self.one_waiting(one),
                many => crate::i18n::count(&format!("status.many.{}", many[0].kind()), many.len()),
            })
            .collect();
        // How long the list has held, once past a minute: a line with no time reads as now.
        let held = self
            .activity_since_ms
            .and_then(|at| crate::app::model_card::ago(at, self.now_ms, 60_000))
            .map(|a| crate::i18n::tf("status.for", &[("how", a.trim_end_matches(" ago"))]))
            .unwrap_or_default();
        crate::i18n::tf(
            "status.waiting_on",
            &[("list", &format!("{}{held}", parts.join(" · ")))],
        )
    }

    /// `restoring <session>: N of M rows` - the session as the picker names it, cut short enough that
    /// the count survives a narrow row, which is cut from the right.
    fn restoring_words(&self, done: u64, total: u64) -> String {
        const NAME_ROOM: usize = 40;
        let name = self.session_label(&self.session_id);
        let name = if visible_width(&name) > NAME_ROOM {
            trim_to(&name, NAME_ROOM)
        } else {
            name
        };
        crate::i18n::tf(
            "status.restoring",
            &[
                ("name", name.as_str()),
                ("done", &done.to_string()),
                ("total", &total.to_string()),
            ],
        )
    }

    /// One entry of the list, named: a child by the name the subagents pane gives it, everything
    /// else by the kind and the id - `job j8032`, `monitor ci`, `ask adj-s1-0001`, `turn` - in the
    /// language the head draws in, never by the daemon's own label, which is data.
    fn one_waiting(&self, w: &Waiting) -> String {
        match w {
            Waiting::Child(id) => {
                crate::i18n::tf("status.one.child", &[("name", &self.child_label(id))])
            }
            // A limit's words are the daemon's whole sentence (`paused until 21:02:27 UTC`), and a
            // label built in front of them would say the same thing twice.
            Waiting::Limit(_) => w.label(),
            _ => match w.id() {
                "" => crate::i18n::t(&format!("status.one.{}", w.kind())).to_string(),
                id => crate::i18n::tf(&format!("status.one.{}", w.kind()), &[("id", id)]),
            },
        }
    }

    /// Where the cursor is, while the editor pane has the keys: the head owns the one status row,
    /// so the whole of what rano's own `Ln/Col` line said - `file · line:col · modified`.
    fn editor_place(&self) -> Option<Line> {
        let p = self.edit_pane.as_ref().filter(|_| self.editor_focused())?;
        let title = p.ed.frame_title();
        let at = p.ed.position();
        let file = match self.editor_name().unwrap_or_default() {
            name if name.is_empty() => crate::i18n::t("status.no_file").to_string(),
            name => name,
        };
        let line = match at.line {
            Some(n) => format!("{n}:{}", at.column),
            None => format!("col {}", at.column),
        };
        let mut out = Line::new(vec![
            Span::role(file, Role::Strong),
            Span::raw(" · "),
            Span::role(line, Role::Faint),
        ]);
        if title.read_only {
            out.spans.push(Span::role(
                format!(" · {}", crate::i18n::t("status.view_only")),
                Role::Faint,
            ));
        } else if title.modified {
            out.spans.push(Span::role(
                format!(" · {}", crate::i18n::t("status.modified")),
                Role::Pending,
            ));
        }
        Some(out)
    }

    /// The status row whole - the turn's words, then a progress, then the transients - and what a
    /// click opens when the row left something out. The fit ladder reserves this row whether or
    /// not a turn runs, so the transients are drawn IN it and the transcript loses no line.
    pub(crate) fn status_row(&self, w: usize) -> (String, Option<(String, String)>) {
        let mut turn = self.turn_line(w);
        // The pane's place leads the row while it has the keys: one status row on the screen, and
        // rano's own line is quiet unless it has a prompt or a flash to show.
        if let Some(mut place) = self.editor_place() {
            if turn.width() > 0 {
                place.spans.push(Span::role(" · ", Role::Faint));
                place.spans.extend(turn.spans);
            }
            turn = rano::render::text::truncate_owned(place, w);
        }
        // The door's wait is one state and the progress fills do not outrank it: a filling tick
        // during a held first byte does not turn the row into another operation.
        let wait_wins = self
            .turn
            .as_ref()
            .is_some_and(|t| self.door_wait(t).is_some());
        let progress = if wait_wins {
            None
        } else {
            self.progress_shown()
        };
        let Some((forms, detail, more)) = progress else {
            let (line, cut, _) = self.with_transients(turn, w);
            let click = cut.then(|| {
                (
                    "notice".to_string(),
                    self.notice.clone().unwrap_or_default(),
                )
            });
            return (row(&self.with_writing(line, w), self.cfg.palette()), click);
        };
        let last = forms.len() - 1;
        for (i, form) in forms.iter().enumerate() {
            let Some((line, label_cut)) =
                crate::ui::progress_row::with_progress(&turn, form, w, self.now_ms)
            else {
                // Not even the label fits after the turn's words: the row is the turn's.
                let (line, cut, _) = self.with_transients(turn, w);
                let click = if cut {
                    Some((
                        "notice".to_string(),
                        self.notice.clone().unwrap_or_default(),
                    ))
                } else {
                    Some(("progress".to_string(), detail))
                };
                return (row(&self.with_writing(line, w), self.cfg.palette()), click);
            };
            // A fuller form that does not fit whole is passed over for the next one.
            if i < last && label_cut {
                continue;
            }
            let (line, cut, whole) = self.with_transients(line, w);
            if whole || i == last {
                let click = if cut {
                    Some((
                        "notice".to_string(),
                        self.notice.clone().unwrap_or_default(),
                    ))
                } else if i > 0 || more || label_cut {
                    Some(("progress".to_string(), detail))
                } else {
                    None
                };
                return (row(&self.with_writing(line, w), self.cfg.palette()), click);
            }
        }
        unreachable!("the last form always returns")
    }

    /// `line` with the transients after it, by [`App::status_row`]'s rules: the line, whether the
    /// flash notice was cut, and whether every transient was drawn whole.
    fn with_transients(&self, mut line: Line, w: usize) -> (Line, bool, bool) {
        use rano::render::Span;
        let mut notice_cut = false;
        let mut whole = true;
        let hint = format!(" · {}", crate::ui::transcript::line_cards::CLICK);
        for (text, role, is_notice) in self.transients() {
            // The notice carries its own `· ` mark; the others are joined by one.
            let sep = match (line.width(), is_notice) {
                (0, _) => "",
                (_, true) => " ",
                (_, false) => " · ",
            };
            let room = w.saturating_sub(line.width() + visible_width(sep));
            let text = text.replace('\n', " ");
            let shown = if visible_width(&text) <= room {
                text
            } else if is_notice && room >= visible_width(&hint) + TRANSIENT_MIN {
                notice_cut = true;
                whole = false;
                format!("{}{hint}", trim_to(&text, room - visible_width(&hint)))
            } else if !is_notice && room >= TRANSIENT_MIN {
                whole = false;
                trim_to(&text, room)
            } else {
                whole = false;
                break;
            };
            if !sep.is_empty() {
                line.spans.push(Span::raw(sep.to_string()));
            }
            line.spans.push(Span::role(shown, role));
            if notice_cut {
                break;
            }
        }
        (line, notice_cut, whole)
    }

    /// The transient one-liners, in the order the row gives them up last-first: the store being
    /// newer than this daemon first (a cut row drops from the END, and "restart this daemon" most
    /// needs its room), then the link, the boot step, the switch, the notice.
    pub(crate) fn transients(&self) -> Vec<(String, Role, bool)> {
        let mut out = Vec::new();
        if let Some(said) = &self.store_newer {
            out.push((format!("⚠ {said}"), Role::Failure, false));
        }
        if let Some(why) = self.link_blip() {
            out.push((
                format!("⚠ daemon connection is down — reconnecting. {why}"),
                Role::Pending,
                false,
            ));
        }
        if let Some(step) = &self.booting {
            out.push((format!("daemon {step}"), Role::Pending, false));
        }
        // A child's page: the body is a child with no session, so the row says whose page the reader is
        // looking at. A page is not a move, which is why `switching_to` is silent for it.
        if let Some(line) = self.child_page_line() {
            out.push((line, Role::Pending, false));
        }
        // A switch in flight: the rows on screen are the session being LEFT, so without this the
        // head says nothing about the only thing happening. Above the notice, being a state
        // rather than an acknowledgement; it goes when that session's `Hello` lands.
        if let Some(to) = self.switching_to() {
            out.push((format!("switching to {to}…"), Role::Pending, false));
        }
        // `/remote-control on` is a chip on the box's bottom edge (`bottom_markers`), not a row.
        // `/priority interactive|background`: the operator's word over the rule, drawn only while
        // it moves the claim off what `auto` would have made. A session already in the queue the
        // word asks for says nothing, and `auto` itself draws nothing either.
        if let Some(word) = &self.priority_word {
            let pinned = match word.as_str() {
                "interactive" => "interactive",
                "background" => "batch",
                _ => "",
            };
            // The daemon's auto rule, as the head reads it: the front queue while a person can see
            // the session, and a terminal that has not said otherwise still counts as looking. The
            // same function the head sends the daemon, so the mark cannot claim a move the daemon
            // would not have made.
            let auto = if self.head_visible() {
                "interactive"
            } else {
                "batch"
            };
            if !pinned.is_empty() && pinned != auto {
                out.push((format!("priority {word}"), Role::Faint, false));
            }
        }
        if let Some(n) = &self.notice {
            out.push((format!("· {n}"), Role::Keyword, true));
        }
        out
    }

    /// `line` with the call being written after it, when that fits. The segment is the row's FIRST
    /// casualty and never costs it anything else: it says only that the model is talking, where the
    /// rest of the row says how long something has waited or what it is waiting for, so a row too
    /// narrow for both keeps the numbers and loses this.
    fn with_writing(&self, mut line: Line, w: usize) -> Line {
        let Some(words) = crate::ui::transcript::call::writing_call_words(self) else {
            return line;
        };
        let sep = if line.width() == 0 { "" } else { " · " };
        if visible_width(&words) + visible_width(sep) > w.saturating_sub(line.width()) {
            return line;
        }
        if !sep.is_empty() {
            line.spans.push(Span::raw(sep.to_string()));
        }
        line.spans.push(Span::role(words, Role::Pending));
        line
    }

    /// The link is down and has been for less than [`LINK_IMPATIENT_MS`]: the reason, for the
    /// status row. `None` while attached, and `None` once the head is impatient - from then on
    /// [`App::link_line`] says it, with how long and what to do.
    pub(crate) fn link_blip(&self) -> Option<&str> {
        match &self.link {
            Link::Reconnecting { since_ms, why, .. }
                if self.now_ms.saturating_sub(*since_ms) < LINK_IMPATIENT_MS =>
            {
                Some(why.as_str())
            }
            _ => None,
        }
    }

    /// When the oldest open card of this session's own was asked: `Some(0)` for one with no clock.
    /// A subagent's card is the child's wait, not this turn's.
    pub(crate) fn blocking_card_since(&self) -> Option<u64> {
        self.open
            .iter()
            .filter(|d| d.subagent.is_none())
            .map(|d| d.asked_ts)
            .min()
    }

    /// The retry series still trying, while nothing of the round has streamed: the status row then
    /// counts the series' attempts, the same count its notice gives, and not the send's own place.
    pub(crate) fn live_retry(&self) -> Option<&crate::app::Retry> {
        let t = self.turn.as_ref()?;
        if t.generated_tokens > 0 || !t.text.raw().is_empty() {
            return None;
        }
        self.notes.iter().rev().find_map(|(_, n)| match n {
            Note::Retrying(r) if r.live() => Some(r),
            _ => None,
        })
    }

    /// What the daemon is holding back from the model, in a few words (`held: 2 jobs · 1 room
    /// line`), or `None`. Results are held only so a running turn is not interrupted, and room
    /// lines until their quiet window passes, so it sits after the turn's own words.
    /// The call this turn is blocked on: the newest that is running. `None` while the model
    /// generates, or when no call runs.
    pub(crate) fn blocking_call(&self) -> Option<&crate::app::CallRow> {
        self.turn
            .as_ref()?
            .calls
            .iter()
            .rev()
            .find(|c| matches!(c.state, letibot_sessionlog::view::CallState::Running))
    }

    /// The row while the turn waits on a call: what runs, when it stops holding the turn, and the
    /// turn's own clock. The call's row above carries the command and its elapsed time.
    fn call_wait_line(&self, c: &crate::app::CallRow, status: &TurnStatus, w: usize) -> Line {
        let tone = if status.slow {
            Role::Pending
        } else {
            Role::Success
        };
        // The same words the call's own card wears: the status row names the tool, and a mounted
        // MCP id is not a word a person reads while they wait.
        let mut said = format!("Running {}", crate::ui::labelled(&c.name));
        let start = if c.started_at != 0 {
            c.started_at
        } else {
            c.started_ms
        };
        // The call's own clock: a long tool is visibly still counting, not stuck.
        if start != 0 && self.now_ms >= start {
            said.push_str(&format!(
                " · {}",
                rano::agent::text::duration(self.now_ms - start)
            ));
        }
        if let Some(h) = c.holds.as_ref().filter(|_| start != 0) {
            let ran = self.now_ms.saturating_sub(start);
            let left = rano::agent::text::duration(h.after_ms.saturating_sub(ran));
            said.push_str(&match h.then.as_str() {
                "background" => format!(" · background in {left}"),
                _ => format!(" · stops in {left}"),
            });
        }
        if let Some(ms) = status.elapsed_ms {
            said.push_str(&format!(" · turn {}", rano::agent::text::duration(ms)));
        }
        // The two ways out, since a call that runs looks the same as one that hangs: esc twice ends the
        // turn and the command with it, ctrl-o moves the command to the background.
        let ways = if c.name == "bash" {
            "esc stops the command · esc esc the turn · ctrl-o backgrounds it"
        } else {
            "esc esc stops the turn"
        };
        let line = Line::new(vec![
            Span::role(rano::agent::text::spinner(self.now_ms).to_string(), tone),
            Span::raw(" "),
            Span::role(said, tone),
            Span::role(format!(" · {ways}"), Role::Faint),
        ]);
        rano::render::text::truncate_owned(line, w)
    }

    pub(crate) fn held_label(&self) -> Option<String> {
        let (jobs, subagents, failed, room) = self.held?;
        let n = |k: u64, one: &str, many: &str| match k {
            0 => None,
            1 => Some(format!("1 {one}")),
            k => Some(format!("{k} {many}")),
        };
        let kinds: Vec<String> = [
            n(jobs, "job", "jobs"),
            n(subagents, "subagent", "subagents"),
            n(room, "room line", "room lines"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if kinds.is_empty() {
            return None;
        }
        let failed = match failed {
            0 => String::new(),
            f if f == jobs + subagents => " (failed)".to_string(),
            f => format!(" ({f} failed)"),
        };
        // While a call blocks the turn, what is held is said when the call returns.
        if self.blocking_call().is_some() {
            return Some(format!("after this call: {}{failed}", kinds.join(" · ")));
        }
        Some(format!("held: {}{failed}", kinds.join(" · ")))
    }

    /// The door's wait the row is showing: queued when the door named a depth, else waiting for
    /// its first byte. A fold, a running call and an active prefill own the row instead.
    fn door_wait<'a>(&'a self, t: &'a TurnPane) -> Option<DoorWait<'a>> {
        let folding = self.compacting.is_some() || self.compaction_pending.is_some();
        if !self.turn_busy()
            || folding
            || self.blocking_call().is_some()
            || t.progress
                .as_ref()
                .is_some_and(|p| p.total > 0 && p.processed < p.total)
        {
            return None;
        }
        if let Some((queued, door, place)) = self.door_queue.as_ref() {
            return Some(DoorWait::Queued {
                queued: *queued,
                door,
                place: place.as_ref(),
            });
        }
        self.first_byte.as_ref().map(DoorWait::Waiting)
    }

    /// The turn is slow: the model should be emitting and nothing has arrived for
    /// [`SLOW_AFTER_MS`]. Gated on `turn_generating` and NOT `turn_busy`, because a silent
    /// `cargo test` is a call, not a slow model, and a yellow row through it trains readers off.
    pub(crate) fn turn_slow(&self) -> bool {
        self.turn.is_some()
            && self.turn_generating()
            && self.last_event_at != 0
            && self.now_ms.saturating_sub(self.last_event_at) > SLOW_AFTER_MS
    }
}

/// The wait before a door's first byte, in the row's own words:
/// `waiting for glm-coding/glm-5.4 · 700k sent cold · attempt 2 of 3 · 45s of 2m00s`.
///
/// The facts are the daemon's ([`FirstByteWait`]); the clock is the head's, counted from the envelope
/// that announced this SEND - which is what makes the row move while not one byte of the answer
/// exists. A narrow row drops facts and keeps the clock, the only thing on it that changes on its own.
fn first_byte_line(wait: &FirstByteWait, now_ms: u64, w: usize, slow: bool) -> Line {
    let tone = if slow { Role::Pending } else { Role::Success };
    let elapsed = now_ms.saturating_sub(wait.since_ms);
    // `45s of 2m00s`, or the bare clock for a door with no first-byte bound of its own (the local
    // one, whose silence is its own prefill and not a hang).
    let clock = match wait.deadline_ms {
        Some(limit) => format!("{a} of {b}", a = span(elapsed), b = span(limit)),
        None => span(elapsed),
    };
    let attempt = (wait.attempt > 0).then(|| format!("attempt {} of {}", wait.attempt, wait.of));
    let size = (wait.tokens > 0).then(|| {
        format!(
            "{} sent{}",
            tokens(wait.tokens),
            if wait.cold { " cold" } else { "" }
        )
    });
    let mood = |model: &str, parts: Vec<Option<String>>| {
        let mut s = format!("waiting for {model}");
        for p in parts.into_iter().flatten() {
            s.push_str(" · ");
            s.push_str(&p);
        }
        s
    };
    // Longest first, and each is the one above with a fact DROPPED - never with one invented. The size
    // gives way before the attempt does, and the clock is the last thing to go.
    let candidates = [
        mood(
            &wait.model,
            vec![size.clone(), attempt.clone(), Some(clock.clone())],
        ),
        mood(&wait.model, vec![attempt.clone(), Some(clock.clone())]),
        mood(&wait.model, vec![Some(clock.clone())]),
        format!("waiting · {clock}"),
        "waiting".to_string(),
    ];
    // The spinner and its space are drawn in front of every candidate.
    let room = w.saturating_sub(2);
    let text = candidates
        .into_iter()
        .find(|c| visible_width(c) <= room)
        .unwrap_or_else(|| "waiting".to_string());
    Line::new(vec![
        Span::role(rano::agent::text::spinner(now_ms).to_string(), tone),
        Span::raw(" "),
        Span::role(text, tone),
    ])
}

/// The row while a retry series runs: `retry 11 · 503 server error · sent again 4s`, the attempt
/// count the notice gives. Facts drop from the right as the row narrows.
fn retry_line(r: &crate::app::Retry, wait: Option<&FirstByteWait>, now_ms: u64, w: usize) -> Line {
    let count = format!("retry {}", r.attempts);
    let clock = match (wait.filter(|f| f.since_ms >= r.moved_ms), r.next_ms) {
        (Some(f), _) => format!("sent again {}", span(now_ms.saturating_sub(f.since_ms))),
        (None, Some(next)) if next > now_ms => format!(
            "again at {} (in {})",
            crate::ui::transcript::turn::local_clock(now_ms, next),
            span(next - now_ms)
        ),
        (None, _) => format!("failed {} ago", span(now_ms.saturating_sub(r.moved_ms))),
    };
    let candidates = [
        format!("{count} · {} · {clock}", r.reason()),
        format!("{count} · {}", r.reason()),
        format!("{count} · {clock}"),
        count.clone(),
    ];
    let room = w.saturating_sub(2);
    let text = candidates
        .into_iter()
        .find(|c| visible_width(c) <= room)
        .unwrap_or(count);
    let text = trim_to(&text, room);
    Line::new(vec![
        Span::role(
            rano::agent::text::spinner(now_ms).to_string(),
            Role::Pending,
        ),
        Span::raw(" "),
        Span::role(text, Role::Pending),
    ])
}

/// A door holding this prompt for a slot: `queued behind N at HOST`, including the short `N queued`
/// spelling older rows used, with the wait's size/attempt/clock while it has them.
#[allow(clippy::too_many_arguments)]
fn queued_line(
    queued: u64,
    door: &str,
    place: Option<&letibot_sessionlog::DoorPlace>,
    wait: Option<&FirstByteWait>,
    elapsed_ms: Option<u64>,
    now_ms: u64,
    w: usize,
    slow: bool,
) -> Line {
    let tone = if slow { Role::Pending } else { Role::Success };
    use letibot_sessionlog::DoorPlace;
    // The door's own place for this request, when it says one: no first-byte deadline runs then.
    // The estimate that comes with it is a part of its own, so a row that narrows drops the
    // door's guess before it drops the place.
    let (head, short, eta) = match place {
        Some(DoorPlace::Queued {
            position,
            depth,
            eta_ms,
        }) => {
            let of = depth.map(|d| format!(" of {d}")).unwrap_or_default();
            let short = format!("queued #{position}{of}");
            (format!("{short} at {door}"), short, eta_ms.map(eta_words))
        }
        Some(DoorPlace::Restoring { done, total, .. }) => {
            let short = match total {
                0 => "restoring".to_string(),
                _ => format!("restoring {}/{} tokens", tokens(*done), tokens(*total)),
            };
            (format!("{short} at {door}"), short, None)
        }
        None => (
            format!("queued behind {queued} at {door}"),
            format!("{queued} queued"),
            None,
        ),
    };
    let clock = match wait {
        Some(wait) => {
            let elapsed = now_ms.saturating_sub(wait.since_ms);
            Some(match wait.deadline_ms {
                Some(limit) if place.is_none() => {
                    format!("{a} of {b}", a = span(elapsed), b = span(limit))
                }
                _ => span(elapsed),
            })
        }
        None => elapsed_ms.map(rano::agent::text::duration),
    };
    let attempt = wait
        .filter(|w| w.attempt > 0)
        .map(|w| format!("attempt {} of {}", w.attempt, w.of));
    let size = wait.filter(|w| w.tokens > 0).map(|w| {
        format!(
            "{} sent{}",
            tokens(w.tokens),
            if w.cold { " cold" } else { "" }
        )
    });
    let join = |parts: &[Option<String>]| -> String {
        parts
            .iter()
            .flatten()
            .fold(None::<String>, |acc, p| {
                Some(match acc {
                    Some(mut s) => {
                        s.push_str(" · ");
                        s.push_str(p);
                        s
                    }
                    None => p.clone(),
                })
            })
            .unwrap_or_default()
    };
    // Beside the head only when the head does not already say it.
    let also = (!head.contains(&short)).then(|| short.clone());
    // With the estimate first and then without it: the door's guess goes before the size, the
    // attempt and the wait's own clock, which is what the row has always said.
    let mut candidates = Vec::new();
    for with_eta in [true, false] {
        let eta = with_eta.then(|| eta.clone()).flatten();
        candidates.push(join(&[
            Some(head.clone()),
            also.clone(),
            eta.clone(),
            size.clone(),
            attempt.clone(),
            clock.clone(),
        ]));
        candidates.push(join(&[
            Some(head.clone()),
            also.clone(),
            eta.clone(),
            size.clone(),
            clock.clone(),
        ]));
        candidates.push(join(&[
            Some(head.clone()),
            also.clone(),
            eta.clone(),
            attempt.clone(),
            clock.clone(),
        ]));
        candidates.push(join(&[
            Some(head.clone()),
            also.clone(),
            eta.clone(),
            clock.clone(),
        ]));
        candidates.push(join(&[Some(head.clone()), also.clone(), eta]));
    }
    candidates.push(join(&[Some(short.clone()), clock.clone()]));
    candidates.push(short);
    candidates.push(join(&[Some(head), clock.clone()]));
    candidates.push(clock.unwrap_or_else(|| "queued".to_string()));
    let room = w.saturating_sub(2);
    let text = candidates
        .into_iter()
        .find(|c| visible_width(c) <= room)
        .unwrap_or_else(|| "queued".to_string());
    Line::new(vec![
        Span::role(spinner_str(now_ms), tone),
        Span::raw(" "),
        Span::role(text, tone),
    ])
}

/// The door's estimate of what is left before the first token, beside the place it stands in:
/// `first token ~1m40s`. The tilde is the whole claim - the door estimates, it does not promise -
/// and a wait shorter than a second is said as one rather than as `~0s`.
fn eta_words(ms: u64) -> String {
    format!("first token ~{}", span(ms.max(1_000)))
}

fn spinner_str(now_ms: u64) -> String {
    rano::agent::text::spinner(now_ms).to_string()
}

/// Live decode progress while the round generates: tokens so far, their rate since the first,
/// and the turn's own elapsed clock.
fn generating_line(t: &crate::app::TurnPane, status: &TurnStatus, w: usize) -> Line {
    let tone = if status.slow {
        Role::Pending
    } else {
        Role::Success
    };
    let now = if status.now_ms >= t.gen_started_ms {
        status.now_ms
    } else {
        t.gen_last_ms
    };
    let since = now.saturating_sub(t.gen_started_ms);
    let rate = if since > 0 {
        ((t.generated_tokens as u128 * 1000 + since as u128 / 2) / since as u128) as u64
    } else {
        0
    };
    let word = if thinking(t) {
        "Thinking"
    } else {
        "Responding"
    };
    let mut said = format!(" {word} · {} tok · {} tok/s", t.generated_tokens, rate);
    // A server that has stopped producing mid-answer says for how long: the text drawn from the
    // pacer's backlog keeps moving, and this keeps the count honest about the source.
    let quiet = status.now_ms.saturating_sub(t.gen_last_ms);
    if matches!(t.state, Some(letibot_sessionlog::view::TurnState::Running)) && quiet >= QUIET_MS {
        said.push_str(&format!(" · no token for {}", span(quiet)));
    }
    if let Some(ms) = status.elapsed_ms {
        said.push_str(&format!(" · {}", rano::agent::text::duration(ms)));
    }
    let line = Line::new(vec![
        Span::styled(
            rano::agent::text::spinner(status.now_ms).to_string(),
            rano::render::Style::of(tone).role(tone),
        ),
        Span::role(said, tone),
    ]);
    rano::render::text::truncate_owned(line, w)
}

/// Generation silent this long gets a clause of its own on the row.
const QUIET_MS: u64 = 2_000;

/// Whether the round is thinking now: its last streamed piece was reasoning.
fn thinking(t: &crate::app::TurnPane) -> bool {
    matches!(t.state, Some(letibot_sessionlog::view::TurnState::Running))
        && t.last_channel == Some(letibot_sessionlog::event::DeltaTarget::Reasoning)
}

/// The row while the model thinks on a door that sends no token count: how long it has thought,
/// and the turn's clock.
fn thinking_line(t: &crate::app::TurnPane, status: &TurnStatus, w: usize) -> Line {
    let tone = if status.slow {
        Role::Pending
    } else {
        Role::Success
    };
    let mut said = " Thinking".to_string();
    if t.think_started_ms != 0 {
        let ms = status
            .now_ms
            .max(t.think_last_ms)
            .saturating_sub(t.think_started_ms);
        said.push_str(&format!(" · {}", rano::agent::text::duration(ms)));
    }
    if let Some(ms) = status.elapsed_ms {
        said.push_str(&format!(" · turn {}", rano::agent::text::duration(ms)));
    }
    let line = Line::new(vec![
        Span::role(spinner_str(status.now_ms), tone),
        Span::role(said, tone),
    ]);
    rano::render::text::truncate_owned(line, w)
}

/// The row while the round waits for a seat on a full self-hosted server, in the daemon's words.
fn seat_wait_line(said: &str, held_ms: u64, turn_ms: Option<u64>, now_ms: u64, w: usize) -> Line {
    let tone = if held_ms > SLOW_AFTER_MS {
        Role::Pending
    } else {
        Role::Success
    };
    let mut text = format!(" {} · {}", said.replace('`', ""), span(held_ms));
    if let Some(ms) = turn_ms {
        text.push_str(&format!(" · turn {}", rano::agent::text::duration(ms)));
    }
    let line = Line::new(vec![
        Span::role(spinner_str(now_ms), tone),
        Span::role(text, tone),
        Span::role(" · esc esc stops the turn", Role::Faint),
    ]);
    rano::render::text::truncate_owned(line, w)
}

/// `45s`, `2m00s` - a wait spelled the way the row's own clock spells it: no decimals, and a minute
/// only when there is one (the shape `harnessd::restart::span` gives a span in the log).
fn span(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}
