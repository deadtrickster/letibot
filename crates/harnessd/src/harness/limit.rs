//! A usage limit is not a failure: what a session does when its provider puts a time on one.
//! The rule - never fail on a limit with a known reset - and the two answers to it:
//! park the session until the reset, or move it to a model that is not limited and move back after.

use std::collections::BTreeMap;

use super::*;

/// The spread a park adds to the provider's own instant: two sessions refused together must not
/// call together. This is the MEAN - each park draws its own, [`letibot_http::retry::spread`]'s
/// percent either way, because a fixed couple of seconds puts a fleet back in step.
pub(crate) const PARK_JITTER_MS: u64 = 2_000;

/// One park: when the turn is owed again, which model refused, and what it said.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LimitPark {
    /// The instant the turn is owed again, on the clock a park is measured by.
    pub until_ms: u64,
    /// The provider's own reset, unbounded. Later than `until_ms` when the park hit its bound
    /// ([`letibot_http::reset::LONGEST`]) and the turn is only asked again, not lifted.
    pub reset_ms: u64,
    /// The model that refused, in `/models` spelling.
    pub model: String,
    /// The provider's own words, one line - the operator's copy, never the model's.
    pub said: String,
    /// Whether `reset_ms` is an instant the PROVIDER stated - a wall clock in its prose, or the
    /// reset its own usage endpoint reports - rather than one this build inferred from the width
    /// of a window (`for 5 hour`) or from a bare `Retry-After`. Every sentence about the park is
    /// worded from this: a guessed instant has not arrived merely because the clock passed it.
    #[serde(default)]
    pub stated: bool,
    /// The `[fallback]` doors this park waits for a seat on: every one was full when the limit hit.
    /// `None` waits for the reset alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seats: Option<SeatQueue>,
}

/// A parked session's place behind full `[fallback]` doors: the first with a free seat takes it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SeatQueue {
    /// The doors, in `/models` spelling and the list's order.
    pub doors: Vec<String>,
    /// When their servers are asked next, on the clock a park is measured by.
    pub ask_ms: u64,
}

/// How often a parked session asks the full doors for a seat. Longer than a round's own beat: this
/// lasts for hours, on the thread that serves other sessions.
const SEAT_BEAT_MS: u64 = 10_000;

impl LimitPark {
    /// The instant in a person's words - `21:02:27 UTC` - for the status row and every sentence
    /// that says when the park ends.
    pub fn until_words(&self) -> String {
        clock_words(self.until_ms)
    }
}

/// A switch back to the model a limit moved this session off, when it may be made, and the turn
/// the move owes while no model has answered it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct LimitReturn {
    /// The model that was limited, in `/models` spelling.
    pub model: String,
    pub at_ms: u64,
    /// The model the limit moved this session to, while the work it carried is still owed: the
    /// continuation failed there - a dead account, another limit, anything - and nothing re-ran
    /// the turn. The operator's 11:41: the limit lifted, the session was put back on its model, and
    /// it sat idle. `None` once any model answered, which is what the operator typing on does
    /// too. At the lift this is the turn taken up ONCE ([`Harness::take_the_turn_a_limit_owed`]).
    #[serde(default)]
    pub owed: Option<String>,
    /// A model a person or a seat chose while this way back stood. The lift undoes only the
    /// switch the limit itself forced, so with a pick standing it is spent and the pick kept.
    #[serde(default)]
    pub picked: Option<Pick>,
}

/// A model a person or a seat chose, and when: `/models` at a head, `leticode_model` from a seat.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Pick {
    /// The model, in `/models` spelling.
    pub model: String,
    /// When it was chosen, on the clock a park is measured by.
    pub at_ms: u64,
}

/// Early re-tries of a park ([`crate::config::Config::limit_probe`]): a park comes due at the next
/// step rather than the reset, and the first answer lifts it.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Probing {
    /// Re-tries refused since the last answer: the index of the next step.
    refused: usize,
    /// The park the re-try in flight was lifted from: its model and its reset.
    asked: Option<(String, u64)>,
    /// This session's jitter state, seeded afresh per session: two sessions parked together draw
    /// different instants, and the same session keeps drawing from one state.
    #[serde(skip, default = "letibot_http::retry::fresh_seed")]
    rng: u64,
    /// The offset this episode's parks add, once drawn. A re-try that drew again would move the
    /// reset it is counting to, and the reset is the provider's fact, not this build's.
    #[serde(default)]
    jitter: Option<u64>,
    /// Whether the standing episode's instant was stated by the provider. A guessed one earns no
    /// transcript row at the ask - only a round the provider took proves anything - and every
    /// refused ask of it moves the next one a step out.
    #[serde(default)]
    stated: bool,
    /// This episode's row has been said. One per episode however often the parked turn is asked
    /// again: rows are append-only, and a row per wake grows the conversation for ever and claims
    /// a lift each time it is written.
    #[serde(default)]
    noted: bool,
}

impl Default for Probing {
    fn default() -> Probing {
        Probing {
            refused: 0,
            asked: None,
            rng: letibot_http::retry::fresh_seed(),
            jitter: None,
            stated: false,
            noted: false,
        }
    }
}

impl Probing {
    /// What this park adds to the provider's own instant: [`PARK_JITTER_MS`] moved by up to
    /// [`letibot_http::retry::JITTER_PERCENT`] either way, so two parks do not end in step. Drawn
    /// ONCE per episode, so every re-try of one park counts to the same instant.
    pub(crate) fn jitter_ms(&mut self) -> u64 {
        if let Some(at) = self.jitter {
            return at;
        }
        let drawn = letibot_http::retry::spread(
            std::time::Duration::from_millis(PARK_JITTER_MS),
            &mut self.rng,
        );
        let ms = u64::try_from(drawn.as_millis()).unwrap_or(PARK_JITTER_MS);
        self.jitter = Some(ms);
        ms
    }
}

/// Everything a session knows about its limits, as the session row keeps it. One record, so a
/// restart cannot bring back half of it: a park without its re-try step, or a way back without
/// the limit that earned it.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct LimitState {
    #[serde(default)]
    park: Option<LimitPark>,
    #[serde(default)]
    probing: Probing,
    #[serde(default, rename = "return")]
    way_back: Option<LimitReturn>,
    #[serde(default)]
    limited: Limited,
}

/// What the limit rule says to do with a failure whose ladder is spent.
pub(crate) enum LimitAnswer {
    /// The provider put a time on it: the reset as it named it, unbounded and without jitter.
    /// `stated` says the instant is the provider's own - a clock in its prose, or the reset its
    /// usage endpoint reports - rather than one read off the width of a window.
    Wait { reset_ms: u64, stated: bool },
    /// A rate limit that named no instant at all: wait the long beat and take the round again.
    Retry,
    /// Not a limit, or one nothing here can lift: the caller fails as it always did.
    GiveUp,
}

/// What one exhausted ladder became - the answer [`Harness::after_the_ladder`] gives the round loop.
pub(crate) enum AfterTheLadder {
    /// The session moved to another model; the caller says it with the `[fallback]` notice,
    /// and `why` is the limit's own sentence for it.
    Moved { next: String, why: String },
    /// The session is parked until the reset; `said` is the turn's whole ending.
    Parked { said: String },
    /// A rate limit with no instant: wait the long beat and take the round again.
    Retry,
    /// Nothing left to try: the turn fails as the tree always failed it.
    Failed,
    /// The limit hook had the operator answer: take the round again now.
    Again,
    /// The limit hook ended the turn; `said` is its ending.
    Stopped { said: String },
}

impl Harness {
    /// Now, on the clock a park is measured by ([`crate::config::LimitClock`]).
    pub fn limit_now_ms(&self) -> u64 {
        self.cfg.limit_clock.now_ms()
    }

    /// The park, when this session is parked.
    pub fn limit_park(&self) -> Option<&LimitPark> {
        self.limit_park.as_ref()
    }

    /// When the turn this park owes comes due, for the worker's own deadline. Now, once the
    /// session has moved off the parked model: the park was that model's, not the session's.
    pub fn limit_park_until(&self) -> Option<u64> {
        let p = self.limit_park.as_ref()?;
        Some(if self.park_moved() {
            self.limit_now_ms()
        } else {
            p.seats
                .as_ref()
                .map_or(p.until_ms, |q| q.ask_ms.min(p.until_ms))
        })
    }

    /// Is the turn this park owes due, as of `now_ms`?
    pub fn limit_park_due(&self, now_ms: u64) -> bool {
        self.limit_park.as_ref().is_some_and(|p| {
            p.until_ms <= now_ms
                || p.seats.as_ref().is_some_and(|q| q.ask_ms <= now_ms)
                || self.park_moved()
        })
    }

    /// Has a switch moved this session off the model it is parked on?
    pub(crate) fn park_moved(&self) -> bool {
        self.limit_park
            .as_ref()
            .is_some_and(|p| p.model != self.model_name())
    }

    /// When the next early re-try of a park made now is due, or `None` when probing is off.
    fn next_probe_ms(&self, now: u64) -> Option<u64> {
        let steps = &self.cfg.limit_probe;
        let step = steps.get(self.limit_probing.refused.min(steps.len().checked_sub(1)?))?;
        Some(now.saturating_add(u64::try_from(step.as_millis()).unwrap_or(u64::MAX)))
    }

    /// The next ask of a park whose last ask was REFUSED, which is a different question from the
    /// early re-try above: the instant that ask waited for has just been contradicted, so the
    /// next one is a step from `now` and nothing pulls it back to the instant that failed. The
    /// step is [`crate::config::Config::limit_probe`]'s, whose LAST entry is therefore the cap the
    /// interval grows to; with probing off there is no schedule, and the park's own bound is the
    /// only one.
    fn step_from(&self, now: u64, jitter: u64) -> u64 {
        let steps = &self.cfg.limit_probe;
        let ms = steps
            .get(
                self.limit_probing
                    .refused
                    .min(steps.len().saturating_sub(1)),
            )
            .map_or(letibot_http::reset::LONGEST, |d| {
                u64::try_from(d.as_millis()).unwrap_or(letibot_http::reset::LONGEST)
            });
        now.saturating_add(ms).saturating_add(jitter)
    }

    /// A round answered. If it was a park's early re-try, the limit cleared before its reset: the
    /// model is no longer limited, and the session's log says when.
    pub(crate) fn a_round_answered(&mut self) {
        self.refused_run = (0, None);
        // The episode's one row, when it was a park on an instant NOBODY stated: such an episode
        // says nothing at the ask, because a refused round proves only that the guess was wrong.
        // A round the provider took is the first fact worth a row, and this is where it lands.
        if !self.limit_probing.stated
            && !self.limit_probing.noted
            && (self.limit_probing.asked.is_some() || self.limit_probing.refused > 0)
        {
            let model = self
                .limit_probing
                .asked
                .as_ref()
                .map(|(m, _)| m.clone())
                .unwrap_or_else(|| self.model_name());
            self.limit_record = Some(format!(
                "{} {} refused this turn as a usage limit that named no reset, and it took the \
                 work after being asked {} - on a backoff, because the instant was guessed. \
                 Nothing it did was lost.",
                crate::restart::LIMIT_EPISODE_OVER,
                model,
                if self.limit_probing.refused == 0 {
                    "once".to_string()
                } else {
                    format!("{} times", self.limit_probing.refused + 1)
                },
            ));
        }
        let was_refused = std::mem::take(&mut self.limit_probing.refused) > 0;
        // The limit is over: the next one is a new episode and draws its own offset.
        self.limit_probing.jitter = None;
        self.limit_probing.stated = false;
        self.limit_probing.noted = false;
        if let Some(pc) = &self.cfg.provider {
            super::door_limits::answered(&pc.name);
            // And the account behind the door is back in, if one was ever out: a call on it just
            // succeeded. Resolved only then - the lookup reads the providers file, and an ordinary
            // answered round must not.
            if super::door_limits::any_account_out()
                && let Some(account) = self.account_of(&pc.name)
            {
                super::door_limits::account_answered(&account);
            }
        }
        // And the turn a limit's move owed is owed no more: a model answered, the work went on.
        if self
            .limit_return
            .as_mut()
            .is_some_and(|r| r.owed.take().is_some())
        {
            self.save_limit_state();
        }
        let Some((model, reset_ms)) = self.limit_probing.asked.take() else {
            if was_refused {
                self.save_limit_state();
            }
            return;
        };
        self.limited.remove(&model);
        self.save_limit_state();
        let now = self.limit_now_ms();
        if reset_ms <= now {
            // The instant was never the provider's (a bare `Retry-After`, a window's width), or it
            // has gone by: the answer is simply that the model took the work, not that anything
            // lifted early.
            self.hub.warn(
                "limit_cleared",
                format!(
                    "{model} answered the re-try at {}, so its limit is over for this session",
                    clock_words(now)
                ),
            );
            return;
        }
        self.hub.warn(
            "limit_cleared_early",
            format!(
                "limit cleared early at {}: {model} answered the re-try, {} before the reset it \
                 named ({})",
                clock_words(now),
                crate::leticode_config::span_words(std::time::Duration::from_millis(
                    reset_ms.saturating_sub(now)
                )),
                clock_words_from(now, reset_ms),
            ),
        );
    }

    /// Clear the park and everything that says it: the status row, the seat, the expired limits.
    fn lift_the_park(&mut self) -> Option<LimitPark> {
        let park = self.limit_park.take()?;
        self.seat.limited(None);
        self.set_limit_row(None);
        let now = self.limit_now_ms();
        self.limited.retain(|_, at| *at > now);
        self.save_limit_state();
        Some(park)
    }

    /// The operator's own prompt on a parked session asks the parked model again now, as an early
    /// re-try: they may have reset the plan, and only the provider can say. A refusal parks again.
    pub fn ask_a_park_now(&mut self) -> bool {
        if self.park_moved() {
            return false;
        }
        let Some(park) = self.lift_the_park() else {
            return false;
        };
        self.limit_probing.asked = Some((park.model.clone(), park.reset_ms));
        self.save_limit_state();
        self.hub.warn(
            "limit_resumed",
            format!(
                "{} is asked again now, before its reset at {}, because the operator sent a \
                 prompt; a refusal parks the turn again",
                park.model,
                clock_words_from(self.limit_now_ms(), park.reset_ms)
            ),
        );
        true
    }

    /// Esc on a parked session: the parked turn ends here, its rows stay, and the record says so
    /// in the harness's voice, so neither the model nor a restart reads the turn as still owed.
    pub fn interrupt_a_park(&mut self, reason: &str) -> Option<String> {
        let park = self.lift_the_park()?;
        self.limit_probing = Probing::default();
        self.limit_record = None;
        self.save_limit_state();
        let now = self.limit_now_ms();
        let said = format!(
            "{} while it was parked on {}'s usage limit (reset {}){}. The turn ends here and \
             nothing more was sent; what it did is kept.",
            crate::restart::PARK_INTERRUPTED,
            park.model,
            clock_words_from(now, park.reset_ms),
            if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            },
        );
        let warning = match self.record_notice(&said) {
            Ok(()) => said.clone(),
            Err(e) => format!("{said} The row could not be written: {e}"),
        };
        self.hub.warn("limit_park_interrupted", warning);
        Some(said)
    }

    /// When the switch back may be made, if one is owed.
    pub fn limit_return_at(&self) -> Option<u64> {
        self.limit_return.as_ref().map(|r| r.at_ms)
    }

    pub fn limit_return_due(&self, now_ms: u64) -> bool {
        self.limit_return
            .as_ref()
            .is_some_and(|r| r.at_ms <= now_ms)
    }

    /// When the next limit clock falls due, from now: the park that resumes the parked turn, and
    /// the switch back a limit owes. `None` when nothing is limited - the common case, which arms
    /// no deadline. The one instant every reader of this harness waits on: a session the daemon
    /// holds ([`crate::sessions::Sessions::next_idle_at`]) and a child's own thread alike.
    pub fn limit_due_at(&self) -> Option<std::time::Instant> {
        let clock = self.limit_now_ms();
        let due = [self.limit_park_until(), self.limit_return_at()]
            .into_iter()
            .flatten()
            .min()?;
        Some(
            std::time::Instant::now() + std::time::Duration::from_millis(due.saturating_sub(clock)),
        )
    }

    /// Is a limit clock due now - the cheap question an idle loop asks before it takes up anything.
    pub fn limit_due(&self) -> bool {
        let now = self.limit_now_ms();
        self.limit_park_due(now) || self.limit_return_due(now)
    }

    /// Is this model limited, as of the clock? Kept per session: a model one session was refused
    /// on says nothing about another session's key.
    pub fn limited_until(&self, model: &str) -> Option<u64> {
        self.limited
            .get(model)
            .copied()
            .filter(|at| *at > self.limit_now_ms())
    }

    /// Record that a model is limited until `until_ms` - the fact a fallback list is filtered by.
    pub(crate) fn note_limited(&mut self, model: &str, until_ms: u64) {
        let now = self.limit_now_ms();
        self.limited.retain(|_, at| *at > now);
        self.limited.insert(model.to_string(), until_ms);
        self.save_limit_state();
        super::door_limits::note_limited(super::door_limits::door_of(model), until_ms);
    }

    /// What the policy says about one failure, asked once the ladder is spent. The reset is the
    /// provider's own instant, unbounded, so a weekly limit is recorded as the day it lifts; a rate
    /// limit that named none is the long retry, not a park, because there is no instant to park until.
    /// `stated_by_the_plan` comes from [`Harness::with_the_plans_reset`]; a clock in the refusal's
    /// own prose states it too, and a window's width does not.
    pub(crate) fn limit_answer(
        &mut self,
        e: &letibot_turn::HttpError,
        stated_by_the_plan: bool,
    ) -> LimitAnswer {
        use letibot_http::retry::{Policy, Trouble};
        if !matches!(Policy::trouble(e), Some(Trouble::RateLimit)) {
            return LimitAnswer::GiveUp;
        }
        let Some(reset_ms) = Policy::reset_unbounded_ms(e, self.limit_now_ms()) else {
            return LimitAnswer::Retry;
        };
        let stated = stated_by_the_plan
            || matches!(e, letibot_turn::HttpError::Status { body, .. }
                if letibot_http::reset::names_a_wall_clock(body));
        let model = self.model_name();
        let jitter = self.limit_probing.jitter_ms();
        self.note_limited(&model, reset_ms.saturating_add(jitter));
        LimitAnswer::Wait { reset_ms, stated }
    }

    /// Park this session on the reset at `reset_ms` and say it with `words`: the status row, the
    /// session's own log, and the turn's ending. The park itself is bounded by
    /// [`letibot_http::reset::LONGEST`], so a weekly limit is asked again rather than slept through.
    /// `stated` is whether the provider said that instant itself; a park on a guessed one writes no
    /// transcript row until a round is taken (see [`Harness::a_round_answered`]). `queue` is the
    /// full `[fallback]` doors whose first free seat ends the park early; empty is none.
    pub(crate) fn park_until(
        &mut self,
        reset_ms: u64,
        words: Option<String>,
        e: &letibot_turn::HttpError,
        stated: bool,
        queue: Vec<String>,
    ) -> String {
        let model = self.model_name();
        let said = said_one_line(&e.to_string(), 200);
        let now = self.limit_now_ms();
        // A re-try that was refused again moves the next one a step out, and the instant it waited
        // for is disproved: from now on the next ask is a step from HERE. That is what stops a
        // short or wrong instant - a bare `Retry-After`, a window read off prose - from being
        // asked at the same minute for hours on end.
        let disproved = self.limit_probing.asked.take().is_some();
        if !disproved {
            // A fresh refusal rather than this episode's re-ask, so the episode's row is owed
            // again: its notice may be said once more, and any record of the last one is stale.
            self.limit_probing.noted = false;
            self.limit_record = None;
        }
        if disproved {
            self.limit_probing.refused += 1;
        }
        let jitter = self.limit_probing.jitter_ms();
        let reset_ms = reset_ms.saturating_add(jitter);
        let bound = now
            .saturating_add(letibot_http::reset::LONGEST)
            .saturating_add(jitter);
        let until_ms = if disproved {
            self.step_from(now, jitter).min(bound)
        } else {
            let probe_ms = self
                .next_probe_ms(now)
                .map_or(u64::MAX, |at| at.saturating_add(jitter));
            reset_ms.min(bound).min(probe_ms)
        };
        let park = LimitPark {
            until_ms,
            reset_ms,
            model: model.clone(),
            said: said.clone(),
            stated,
            seats: (!queue.is_empty()).then(|| SeatQueue {
                doors: queue,
                ask_ms: now.saturating_add(SEAT_BEAT_MS),
            }),
        };
        let words = words.unwrap_or_else(|| park_words(now, &park));
        self.set_a_park(park, &words);
        self.hub.warn(
            "limit_park",
            format!(
                "{model} said `{said}`, so this session is {words}. Nothing is lost - the daemon \
                 opens the turn by itself and a prompt sent meanwhile waits with it. Esc ends the \
                 turn now, and `/models` moves it to another model now."
            ),
        );
        words
    }

    /// Arm a park and put it everywhere it is read: the session row, the status row, the seat.
    fn set_a_park(&mut self, park: LimitPark, words: &str) {
        let row = parked_row(self.limit_now_ms(), &park);
        let until_ms = park.until_ms;
        self.limit_probing.stated = park.stated;
        self.limit_park = Some(park);
        self.save_limit_state();
        self.write_limit_row(Some(row));
        self.seat.limited(Some((until_ms, words.to_string())));
    }

    /// A park queued for a seat takes the first of its doors, in list order, that has one: the move
    /// a limit makes, late. `Some` is the notice the turn goes on with; the park is lifted and the
    /// way back is owed at the reset.
    pub(crate) fn move_to_a_freed_seat(&mut self) -> Option<String> {
        let park = self.limit_park.clone()?;
        let queue = park.seats.clone()?;
        // Past the reset the session's own model is the one to ask.
        if self.park_moved()
            || self.chosen_switch_waiting().is_some()
            || park.reset_ms <= self.limit_now_ms()
        {
            return None;
        }
        let door = queue
            .doors
            .iter()
            .find(|name| self.not_a_fallback_now(name).is_none())?;
        let moved = match self.pend_a_forced_move(door) {
            Ok(target) => self.take_the_fallbacks_move_now(&target),
            Err(why) => {
                self.fallback_skip(door, &why);
                false
            }
        };
        if !moved {
            self.leave_the_queue_of(door);
            return None;
        }
        self.lift_the_park();
        self.limit_probing = Probing::default();
        self.limit_record = None;
        let next = self.model_name();
        self.note_the_way_back_from_a_limit(&park.model, park.reset_ms, Some(next.clone()));
        let why = switch_words(
            &park.model,
            self.limit_now_ms(),
            park.reset_ms,
            self.cfg.wait_if_within,
            &next,
        );
        self.write_limit_row(Some(why.clone()));
        // A watcher was told `limited` at the park; this is the same fact with where the work went.
        self.hub.publish(SessionEvent::ProviderTrouble {
            kind: letibot_http::retry::Trouble::RateLimit.name().to_string(),
            model: park.model.clone(),
            detail: park.said.clone(),
            reset_ms: Some(park.reset_ms),
            count: self.trouble_count.max(1),
            switched_to: Some(next.clone()),
        });
        self.hub.warn(
            "model_fallback",
            format!("[fallback] {why}. A seat freed there, so the parked turn goes on there now."),
        );
        Some(moved_off_words(&park.model, &next))
    }

    /// A queued door that has a seat and still cannot be moved to is asked no more: the same refusal
    /// every beat is a line nobody reads. One that filled in between keeps its place.
    fn leave_the_queue_of(&mut self, door: &str) {
        if matches!(
            self.not_a_fallback_now(door),
            Some(super::turns::FallbackSkip::Full(_))
        ) {
            return;
        }
        let Some(mut park) = self.limit_park.clone() else {
            return;
        };
        if let Some(queue) = park.seats.as_mut() {
            queue.doors.retain(|name| name != door);
        }
        park.seats = park.seats.filter(|q| !q.doors.is_empty());
        let words = park_words(self.limit_now_ms(), &park);
        self.set_a_park(park, &words);
    }

    /// The reset has come: clear the park, say it, and hand back the notice the resumed turn opens
    /// with. `None` when this session is not parked or the instant has not arrived. An empty notice
    /// is the ask going out with NO row: the instant this park waited for was guessed, so nothing
    /// has been proved yet that the transcript should carry.
    pub fn take_a_due_park(&mut self) -> Option<String> {
        if !self.limit_park_due(self.limit_now_ms()) {
            return None;
        }
        if self.park_moved() {
            return self.unpark_after_a_switch();
        }
        if let Some(notice) = self.move_to_a_freed_seat() {
            return Some(notice);
        }
        let now = self.limit_now_ms();
        if let Some(queue) = self.limit_park.as_mut().and_then(|p| p.seats.as_mut()) {
            queue.ask_ms = now.saturating_add(SEAT_BEAT_MS);
        }
        if self.limit_park.as_ref().is_some_and(|p| p.until_ms > now) {
            return None;
        }
        // The cheap question first, where the door answers it: the plan's report of its own windows
        // is one small GET, and one that still shows a window spent means the parked conversation
        // would only be refused again. The turn stays parked and NOTHING IS SENT - which is what
        // keeps a session from re-sending megabytes of context once a minute for hours.
        let parked = self.limit_park.clone()?;
        if let Some(at) = self.the_plans_reset_now() {
            self.hold_the_park_for_the_plan(&parked, at);
            return None;
        }
        let park = self.lift_the_park()?;
        let early = park.until_ms < park.reset_ms;
        // Every ask of a parked turn is a re-try, early or not: a refusal moves the next ask a
        // step out, or a park on a short instant would be re-asked at that instant forever.
        self.limit_probing.asked = Some((park.model.clone(), park.reset_ms));
        self.save_limit_state();
        self.hub.warn(
            "limit_resumed",
            match (park.stated, early) {
                (true, true) => format!(
                    "{} is asked again before its reset at {}, so the turn it stopped goes on by \
                     itself; a refusal parks it again",
                    park.model,
                    clock_words_from(park.until_ms, park.reset_ms)
                ),
                (true, false) => format!(
                    "the limit on {} named its reset as {}, which has passed, so the turn it \
                     stopped goes on by itself - nothing was sent to make that happen",
                    park.model,
                    clock_words(park.reset_ms)
                ),
                (false, _) => format!(
                    "{} is asked again at {}, although its refusal named no reset; a refusal parks \
                     the turn again on a longer step",
                    park.model,
                    clock_words(park.until_ms)
                ),
            },
        );
        // Nothing the provider said supports a row: the instant this park waited for was inferred,
        // so the transcript gains nothing until the model is actually answered.
        if !park.stated {
            return Some(String::new());
        }
        // A park cut short by its bound has not seen the limit lift, and must not say it did.
        let what = if early {
            format!(
                "{} is limited until {} and this turn is asked again at {}",
                park.model,
                clock_words_from(park.until_ms, park.reset_ms),
                clock_words(park.until_ms)
            )
        } else {
            format!(
                "the reset {} named for its limit was {}, and it has passed",
                park.model,
                clock_words(park.reset_ms)
            )
        };
        Some(format!(
            "[limit] {what}; this turn was parked on it and nothing it did was lost. Pick the work \
             up where it stopped and carry on; do not repeat what is already done."
        ))
    }

    /// The plan still reports one of its windows spent and says when that lifts: the parked turn
    /// stays parked, to the earlier of the plan's instant and the next step of the backoff, and no
    /// request goes out. The step advances, so a plan that keeps saying `spent` is read again on a
    /// growing interval rather than every beat.
    pub(crate) fn hold_the_park_for_the_plan(&mut self, parked: &LimitPark, at: u64) {
        let now = self.limit_now_ms();
        self.limit_probing.refused += 1;
        let jitter = self.limit_probing.jitter_ms();
        let reset_ms = at.saturating_add(jitter);
        let until_ms = reset_ms.min(self.step_from(now, jitter));
        let park = LimitPark {
            until_ms,
            reset_ms,
            stated: true,
            ..parked.clone()
        };
        let words = park_words(now, &park);
        self.set_a_park(park, &words);
        self.hub.warn(
            "limit_park_held",
            format!(
                "{} still reports a window spent until {}, so the parked turn was NOT sent again - \
                 the plan is read again at {} and the turn goes out when it says there is room, or \
                 when the backoff asks. Nothing was lost by holding it.",
                parked.model,
                clock_words_from(now, reset_ms),
                clock_words_from(now, until_ms)
            ),
        );
    }

    /// The park lifted by a switch: the new model is not the one that refused, so the parked
    /// request is asked of it now instead of at the reset. `None` when not parked or not moved.
    pub(crate) fn unpark_after_a_switch(&mut self) -> Option<String> {
        if !self.park_moved() {
            return None;
        }
        let park = self.lift_the_park()?;
        self.limit_probing = Probing::default();
        self.limit_record = None;
        self.save_limit_state();
        // The switch was the operator's, not the limit rule's: no way back is owed, so no row
        // says the session is on the new model until a reset.
        self.write_limit_row(None);
        let now = self.limit_now_ms();
        let here = self.model_name();
        self.hub.warn(
            "limit_unparked",
            format!(
                "this session was parked on {}'s limit until {}, and it is on {here} now, so the \
                 parked turn goes on there without waiting for the reset",
                park.model,
                clock_words_from(now, park.reset_ms)
            ),
        );
        Some(moved_off_words(&park.model, &here))
    }

    /// The turn a park owes, opened at the reset by a notice in the harness's voice: the same door
    /// a fallback uses, because the prompt that was refused is still the last thing said and the
    /// model has to be told why it is being asked again.
    pub fn resume_after_limit(&mut self, notice: String) -> Result<Reply, HarnessError> {
        // A record left over from a turn this door did not finish is not this one's to write.
        self.limit_record = None;
        let riding = self.batch_riding_in();
        let batch = riding.as_ref().map(|b| b.text()).unwrap_or_default();
        // The episode says itself ONCE, however many times the parked turn is asked again: rows are
        // append-only, and one per wake grows the conversation for ever and claims a lift each time.
        // An empty `notice` is `take_a_due_park` saying the instant was guessed and there is
        // nothing true to say yet - then the ask goes out with no row at all.
        let say = !notice.is_empty() && !(batch.is_empty() && self.limit_probing.noted);
        let mut text = if say { notice } else { String::new() };
        if !batch.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&batch);
        }
        // The wall is checked BEFORE the send, like every other door: a resumed turn is not more
        // likely to fit, and a first round refused for LENGTH would read as a limit again.
        self.compact_if_at_the_wall();
        self.trail.begin_turn();
        let mut items = Vec::new();
        if say {
            self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
            items.push(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            });
            self.limit_probing.noted = true;
            self.save_limit_state();
        }
        let mut opened = false;
        let out = self.submit_items_then(items, |h| {
            opened = true;
            h.the_batch_stored(riding.as_ref());
        });
        self.the_batch_arrived(riding, opened);
        // The row an episode on a guessed instant owes, written now that the provider has taken a
        // round: this is a turn boundary, so it lands after the answer and never between a call
        // and its result.
        if out.is_ok()
            && let Some(said) = self.limit_record.take()
        {
            self.record_notice(&said)?;
        }
        out
    }

    /// Record the way back a switch earns: the model the limit moved this session off, and when
    /// its limit lifts - and `owed`, the model it moved to, which owes the turn until one answers.
    /// Called where the switch is RECORDED, so the return can never point at a move that did not
    /// happen.
    pub(crate) fn note_the_way_back_from_a_limit(
        &mut self,
        model: &str,
        at_ms: u64,
        owed: Option<String>,
    ) {
        self.limit_return = Some(LimitReturn {
            model: model.to_string(),
            at_ms,
            owed,
            picked: None,
        });
        self.save_limit_state();
    }

    /// The way home a `[fallback]` move left open, asked again at a turn boundary. The one fact that
    /// ends the move is the one this box can know without spending a call: the door it moved off is
    /// no longer marked as unable to pay, because a call on its account succeeded - the main door
    /// ANSWERED again. A mark still standing means the move stands, and this is asked again at the
    /// next boundary; nothing is probed, because the rule is that a marked account is never sent
    /// a call it cannot pay. The switch goes through `/models`' own door, as the limit's way back does.
    pub(crate) fn reconsider_the_fallback_home(&mut self) {
        let Some(home) = self.fallback_home.clone() else {
            return;
        };
        if self.model_name() == home {
            // Already home - by a switch the operator made, or by another move. Nothing to undo.
            self.fallback_home = None;
            return;
        }
        if self.door_out_of_balance(&home).is_some() || self.account_out_of(&home).is_some() {
            return;
        }
        self.fallback_home = None;
        let (provider, model) = crate::slash::split_model_name(&home);
        let Ok((choice, _notes)) = crate::slash::models_choice(
            &provider,
            model.as_deref(),
            None,
            self.cfg.providers_file.as_deref(),
        ) else {
            return;
        };
        // A door this build can no longer resolve, or one that is no longer metered, is not a way
        // home: the session stays where the fallback put it, on a door that answers.
        let crate::slash::ModelChoice::Metered(pc) = choice else {
            return;
        };
        match self.set_provider(Some(pc)) {
            Ok(line) => {
                if let Err(why) = self.persist_provider_choice() {
                    self.hub.warn("model_switch_applied", why);
                }
                self.hub.warn(
                    "fallback_home",
                    format!(
                        "the account behind {home} answered again, so the `[fallback]` move off it \
                         is over: {line}"
                    ),
                );
            }
            // Said once and given up on: a switch that cannot be made now would fail at every
            // boundary, and a line repeated for the session's life is a line nobody reads. The
            // session keeps the door that answers, and `/models` is the door back.
            Err(e) => {
                self.hub.warn(
                    "fallback_home",
                    format!(
                        "the account behind {home} answered again, but the switch back did not \
                         take: {e}. This session stays on {}; `/models {home}` takes it back.",
                        self.model_name()
                    ),
                );
            }
        }
    }

    /// A person or a seat chose this session's model while a limit's way back stands: the lift
    /// undoes only the switch the limit forced, so the choice is kept. The status row's "on X
    /// until then" goes now - the session is where it was put by choice, not until a reset.
    pub(crate) fn note_a_pick(&mut self, model: &str) {
        // The same reason for a fallback's way home: the lift undoes only what a refusal forced,
        // and a model chosen after it stands until another refusal moves it.
        self.fallback_home = None;
        let at_ms = self.limit_now_ms();
        let Some(back) = self.limit_return.as_mut() else {
            return;
        };
        back.picked = Some(Pick {
            model: model.to_string(),
            at_ms,
        });
        self.save_limit_state();
        self.set_limit_row(None);
    }

    /// A switch nobody chose is on - a fallback, the limit's own move - so the model answering
    /// after it is not a pick: a pick the way back held no longer says what answers.
    pub(crate) fn a_forced_switch_leaves_the_pick(&mut self) {
        let spent = self
            .limit_return
            .as_mut()
            .is_some_and(|back| back.picked.take().is_some());
        if spent {
            self.save_limit_state();
        }
    }

    /// The turn a limit's move owed and no model answered, as the notice the lift opens a turn
    /// with - taken, so the lift spends it once. `None` when nothing is owed: the move's
    /// continuation answered, the operator typed on, or this is the second ask.
    pub(crate) fn take_the_turn_a_limit_owed(&mut self) -> Option<String> {
        let back = self.limit_return.as_mut()?;
        let on = back.owed.take()?;
        let model = back.model.clone();
        self.save_limit_state();
        Some(format!(
            "[limit] the limit on {model} lifted at {}, and the turn it moved to {on} failed there \
             - nothing took the work up until now. Pick the work up where it stopped and carry on; \
             do not repeat what is already done.",
            clock_words(self.limit_now_ms())
        ))
    }

    /// The switch back, owed once and made here: `/models`' own door, so a session that moved for a
    /// limit comes home the same way one the operator typed a switch does. `Some` is the row the
    /// caller writes once, whatever the lift came to.
    pub fn return_from_a_limit(&mut self) -> Option<String> {
        let back = self.limit_return.clone()?;
        if !self.limit_return_due(self.limit_now_ms()) {
            return None;
        }
        self.limit_return = None;
        self.save_limit_state();
        if self.model_name() == back.model {
            // Already home: an operator who moved the session back by hand owes nobody a notice.
            self.set_limit_row(None);
            return None;
        }
        if let Some(pick) = &back.picked {
            // A choice made after the limit's move stands. The lift is the limited model's
            // fact now, not a switch, so nothing is sent to make it happen.
            self.set_limit_row(None);
            self.limited.remove(&back.model);
            self.save_limit_state();
            return Some(kept_words(&back.model, pick));
        }
        let (provider, model) = crate::slash::split_model_name(&back.model);
        // Through THIS session's providers file: the model it moved off is one that file carries,
        // and coming home is the same door `/models` would take it back to.
        let Ok((choice, _notes)) = crate::slash::models_choice(
            &provider,
            model.as_deref(),
            None,
            self.cfg.providers_file.as_deref(),
        ) else {
            return Some(format!(
                "the limit on {} lifted, and this build cannot resolve that name any more, so \
                 this session stays on {}",
                back.model,
                self.model_name()
            ));
        };
        let crate::slash::ModelChoice::Metered(pc) = choice else {
            return Some(format!(
                "the limit on {} lifted, and it is not a metered model any more, so this session \
                 stays on {}",
                back.model,
                self.model_name()
            ));
        };
        match self.set_provider(Some(pc)) {
            Ok(line) => {
                self.set_limit_row(None);
                self.limited.remove(&back.model);
                self.save_limit_state();
                if let Err(why) = self.persist_provider_choice() {
                    self.hub.warn("model_switch_applied", why);
                }
                Some(format!("the limit on {} lifted: {line}", back.model))
            }
            Err(e) => Some(format!(
                "the limit on {} lifted, and the switch back did not take: {e}. This session \
                 stays on {}",
                back.model,
                self.model_name()
            )),
        }
    }

    /// Take up what the limit clocks owe this session, in order: the parked turn - asked again at
    /// the reset, or now on the model a switch chose - then the way back with the turn it owed, once.
    /// One body for both threads that may drive a harness ([`crate::sessions::Sessions::resume_due_limits`],
    /// and a child's own in `harness::serve_child_with`); `turn` is the caller's own `Door::Limit` door.
    pub fn resume_due_limits_with(
        &mut self,
        mut turn: impl FnMut(&mut Harness, String) -> Option<Result<Reply, HarnessError>>,
    ) -> usize {
        let sid = self.cfg.session_id.clone();
        let mut taken = 0;
        if let Some(notice) = self.take_a_due_park() {
            match turn(self, notice) {
                Some(Ok(_)) => taken += 1,
                Some(Err(e)) => eprintln!("  {sid} · the turn a limit parked -> {e}"),
                None => {}
            }
        }
        // And the way back, asked after the first turn ended: an answer spends the turn the move
        // owed, so a park and an owed turn are never both taken up for one refusal.
        if self.limit_return_due(self.limit_now_ms()) {
            let owed = self.take_the_turn_a_limit_owed();
            if let Some(said) = self.return_from_a_limit() {
                self.hub().warn("limit_returned", said);
                taken += 1;
            }
            if let Some(notice) = owed {
                match turn(self, notice) {
                    Some(Ok(_)) => taken += 1,
                    Some(Err(e)) => eprintln!(
                        "  {sid} · the turn a limit's move owed, taken up at the lift -> {e}"
                    ),
                    None => {}
                }
            }
        }
        taken
    }

    /// Write the limit state to the session row when it changed. A failed write is said and the
    /// state holds in memory: the park is still right for this daemon.
    pub(crate) fn save_limit_state(&mut self) {
        let Some(store) = &self.store else {
            return;
        };
        let state = LimitState {
            park: self.limit_park.clone(),
            probing: Probing {
                refused: self.limit_probing.refused,
                asked: self.limit_probing.asked.clone(),
                rng: self.limit_probing.rng,
                jitter: self.limit_probing.jitter,
                stated: self.limit_probing.stated,
                noted: self.limit_probing.noted,
            },
            way_back: self.limit_return.clone(),
            limited: self.limited.clone(),
        };
        let empty = state.park.is_none()
            && state.way_back.is_none()
            && state.limited.is_empty()
            && state.probing.refused == 0
            && state.probing.asked.is_none()
            && !state.probing.noted;
        let json = if empty {
            None
        } else {
            match serde_json::to_string(&state) {
                Ok(j) => Some(j),
                Err(e) => {
                    self.hub.warn(
                        "limit_state_unsaved",
                        format!("the limit state could not be encoded: {e}"),
                    );
                    return;
                }
            }
        };
        if json == self.limit_saved {
            return;
        }
        match store.set_limit_state(&self.cfg.session_id, json.as_deref()) {
            Ok(()) => self.limit_saved = json,
            Err(e) => {
                self.hub.warn(
                    "limit_state_unsaved",
                    format!(
                        "the limit state was not written to the session row: {e}. It holds until \
                         this daemon stops"
                    ),
                );
            }
        }
    }

    /// Bring back the limit state the session row holds: the park and its re-try step, the way
    /// back and the limited models. Called after the provider choice is restored, because a park
    /// on another model than the session's is a park a switch already lifted.
    pub fn restore_limit_state(&mut self) {
        let Some(json) = self
            .store
            .as_ref()
            .and_then(|s| s.limit_state(&self.cfg.session_id).ok())
            .flatten()
        else {
            return;
        };
        let state: LimitState = match serde_json::from_str(&json) {
            Ok(s) => s,
            Err(e) => {
                self.hub.warn(
                    "limit_state_unread",
                    format!(
                        "the session row's limit state could not be read ({e}), so it is dropped"
                    ),
                );
                return;
            }
        };
        self.limit_saved = Some(json);
        let now = self.limit_now_ms();
        self.limited = state.limited;
        self.limited.retain(|_, at| *at > now);
        self.limit_return = state.way_back;
        self.limit_probing = state.probing;
        self.limit_park = state.park;
        self.ask_a_restored_park_early(now);
        match self.limit_park.clone() {
            Some(park) => {
                let words = park_words(now, &park);
                self.write_limit_row(Some(parked_row(now, &park)));
                self.seat.limited(Some((park.until_ms, words)));
                self.hub.warn(
                    "limit_park_restored",
                    format!(
                        "this session was parked on {}'s limit when the daemon stopped, so the \
                         parked turn is owed again at {}. The daemon opens it by itself then.",
                        park.model,
                        clock_words_from(now, park.until_ms)
                    ),
                );
            }
            None => self.set_limit_row(None),
        }
        self.save_limit_state();
    }

    /// A park restored at start is asked again now when the provider's usage endpoint shows the
    /// plan has room: a reset by hand or an early lift is otherwise unseen until the stored reset.
    fn ask_a_restored_park_early(&mut self, now: u64) {
        let Some(park) = self.limit_park.as_ref() else {
            return;
        };
        if park.until_ms <= now || park.model != self.model_name() {
            return;
        }
        let Some((preset, creds)) = self.usage_door() else {
            return;
        };
        let Some(url) = letibot_provider::usage::url(preset, &creds) else {
            return;
        };
        let Some(windows) = letibot_provider::usage_poll::fetch(&url, &creds) else {
            return;
        };
        if !super::usage::has_room(&windows) {
            return;
        }
        if let Some(park) = self.limit_park.as_mut() {
            park.until_ms = now;
        }
    }

    /// The status row's own words for a limit, or `None` when nothing is limited: `paused until
    /// 21:02:27`, or `glm limited until 21:02, on deepseek` while the session works elsewhere.
    pub(crate) fn set_limit_row(&self, park: Option<String>) {
        let words = match park {
            Some(park) => Some(park),
            None => self.limit_row_while_moved(),
        };
        self.write_limit_row(words);
    }

    /// Say one set of words on the status row, and let the hub re-derive: the writer every other
    /// row goes through, so no two callers can disagree about what the hub holds.
    pub(crate) fn write_limit_row(&self, words: Option<String>) {
        *self.limit_row.lock().unwrap_or_else(|e| e.into_inner()) = words;
        self.publish_activity();
    }

    /// What the ladder's exhaustion became, decided here so a park, a move and the long retry are
    /// one rule rather than three arms that can drift apart in the round loop.
    pub(crate) fn after_the_ladder(
        &mut self,
        e: &letibot_turn::HttpError,
        tried: &mut Vec<String>,
        stated_by_the_plan: bool,
    ) -> AfterTheLadder {
        use crate::leticode_config::OnLimit;
        if let Some(hooked) = self.limit_hook(e) {
            return hooked;
        }
        let here = self.model_name();
        // Asked first, and for every failure: it is what records `here` as limited when the provider
        // named an instant, which is the fact a fallback list is filtered by.
        match self.limit_answer(e, stated_by_the_plan) {
            LimitAnswer::Wait { reset_ms, stated } => {
                let now = self.limit_now_ms();
                let within = self.cfg.wait_if_within;
                let left = std::time::Duration::from_millis(reset_ms.saturating_sub(now));
                // A model a person or a seat chose is waiting for this turn's end: the limit
                // takes it now, ahead of a park or `[fallback]`, and leaves no way back.
                if let Some(next) = self.chosen_switch_waiting()
                    && self.limited_until(&next).is_none()
                {
                    self.write_limit_row(None);
                    let why = format!(
                        "{here} reset {} - the switch to {next} chosen for this session is made \
                         now",
                        clock_words_from(now, reset_ms)
                    );
                    return AfterTheLadder::Moved { next, why };
                }
                if self.cfg.on_limit == OnLimit::Switch {
                    // A reset this close costs less waited for than a switch there and back.
                    if left < within {
                        let until = reset_ms.saturating_add(self.limit_probing.jitter_ms());
                        let words = wait_words(now, until, within);
                        let said = self.park_until(reset_ms, Some(words), e, stated, Vec::new());
                        return AfterTheLadder::Parked { said };
                    }
                    if let Some(next) = self.fall_back_from(e, tried) {
                        let back_ms = reset_ms.saturating_add(self.limit_probing.jitter_ms());
                        // The move owes the turn until a model answers it: the continuation it
                        // arms runs on `next`, and if THAT fails too - a dead account, another
                        // limit - the lift is what takes the work up, once.
                        self.note_the_way_back_from_a_limit(&here, back_ms, Some(next.clone()));
                        let why = switch_words(&here, now, back_ms, within, &next);
                        self.write_limit_row(Some(why.clone()));
                        return AfterTheLadder::Moved { next, why };
                    }
                }
                // No usable fallback now, so the session waits: for the reset, or for the first seat
                // on a fallback that is only full.
                let queue = match self.cfg.on_limit {
                    OnLimit::Switch => self.fallbacks_worth_queueing_for(tried),
                    OnLimit::Wait => Vec::new(),
                };
                let said = self.park_until(reset_ms, None, e, stated, queue);
                AfterTheLadder::Parked { said }
            }
            LimitAnswer::Retry => AfterTheLadder::Retry,
            LimitAnswer::GiveUp => AfterTheLadder::Failed,
        }
    }

    /// The row a session that MOVED carries: which model is limited, until when, and where the
    /// turns go instead. `None` when nothing is limited or the session is on it.
    pub(crate) fn limit_row_while_moved(&self) -> Option<String> {
        // Only a session a limit MOVED says so: one the operator put on another model - by a
        // switch or by a pick since the move - is not "on X until then", however long the old
        // model stays limited.
        let now = self.limit_now_ms();
        let here = self.model_name();
        let back = self.limit_return.as_ref()?;
        if back.picked.is_some() {
            return None;
        }
        let at = self.limited.get(&back.model).copied().unwrap_or(back.at_ms);
        if at <= now || back.model == here {
            return None;
        }
        Some(switch_words(
            &back.model,
            now,
            at,
            self.cfg.wait_if_within,
            &here,
        ))
    }
}

/// The models this session has been told are limited and when they lift - the order is not a
/// fact, so a `BTreeMap` and one spelling of the reading.
pub(crate) type Limited = BTreeMap<String, u64>;

/// The park in a session's own row, when the session is parked now: the model and provider reset.
/// A switch leaves its old model in `limited` with no park, so this never mistakes a working
/// fallback reviewer for a parked one.
pub(crate) fn the_park_in_the_row(
    store: &letibot_tokencore::store::Store,
    session: &str,
    now_ms: u64,
) -> Option<(String, u64)> {
    let json = store.limit_state(session).ok().flatten()?;
    let state: LimitState = serde_json::from_str(&json).ok()?;
    state
        .park
        .filter(|p| p.reset_ms > now_ms)
        .map(|p| (p.model, p.reset_ms))
}

/// What a session's OWN row says it was limited by: the model and the provider's reset, `None`
/// when nothing is in force. The door for a reader with no harness - the review queue asking what
/// its reviewer died of, and asking again later. The park is the episode's fact and comes first.
pub(crate) fn the_limit_in_the_row(
    store: &letibot_tokencore::store::Store,
    session: &str,
    now_ms: u64,
) -> Option<(String, u64)> {
    let json = store.limit_state(session).ok().flatten()?;
    let state: LimitState = serde_json::from_str(&json).ok()?;
    if let Some(park) = state.park.filter(|p| p.reset_ms > now_ms) {
        return Some((park.model, park.reset_ms));
    }
    state
        .limited
        .into_iter()
        .filter(|(_, at)| *at > now_ms)
        .min_by_key(|(_, at)| *at)
}

/// `21:02:27`, UTC: the instant a provider named, in the one zone this box can compute without a
/// crate. The provider's own text names none, so every word written from a parse says UTC with it.
pub(crate) fn clock_words(ms: u64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    format!("{h:02}:{m:02}:{s:02} UTC")
}

/// `at` as seen from `now`: the bare clock within a day, the weekday within a week, and the date
/// beyond, so a weekly or monthly reset is never read as today's.
pub(crate) fn clock_words_from(now_ms: u64, at_ms: u64) -> String {
    const DAY: u64 = 86_400_000;
    let clock = clock_words(at_ms);
    let ahead = at_ms.saturating_sub(now_ms);
    if ahead < DAY {
        return clock;
    }
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let days = at_ms / DAY;
    // 1970-01-01 was a Thursday.
    let weekday = WEEKDAYS[((days + 4) % 7) as usize];
    if ahead < 6 * DAY {
        return format!("{weekday} {clock}");
    }
    let (y, m, d) = civil_from_days(days as i64);
    format!("{weekday} {y:04}-{m:02}-{d:02} {clock}")
}

/// Howard Hinnant's `civil_from_days`: the date of a day count since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The park that waits by choice: `waiting 12m for the reset at 21:02:27 UTC (under
/// wait_if_within 45m)`.
fn wait_words(now_ms: u64, reset_ms: u64, within: std::time::Duration) -> String {
    use crate::leticode_config::span_words;
    let left = std::time::Duration::from_millis(reset_ms.saturating_sub(now_ms));
    format!(
        "waiting {} for the reset at {} (under wait_if_within {})",
        span_words(left),
        clock_words_from(now_ms, reset_ms),
        span_words(within)
    )
}

/// The move a limit earned: `glm reset Thu 14:00:00 UTC is past wait_if_within 45m - on deepseek
/// until then`.
fn switch_words(
    model: &str,
    now_ms: u64,
    reset_ms: u64,
    within: std::time::Duration,
    next: &str,
) -> String {
    format!(
        "{model} reset {} is past wait_if_within {} - on {next} until then",
        clock_words_from(now_ms, reset_ms),
        crate::leticode_config::span_words(within)
    )
}

/// The lift that kept a pick: `glm-coding/glm-5.4 is back; keeping deepseek/deepseek-flash,
/// chosen at 11:30:00 UTC`. The instant is the pick's, not the lift's.
fn kept_words(limited: &str, pick: &Pick) -> String {
    format!(
        "{limited} is back; keeping {}, chosen at {}",
        pick.model,
        clock_words(pick.at_ms)
    )
}

/// The notice a parked turn goes on with once the session is on another model.
fn moved_off_words(limited: &str, here: &str) -> String {
    format!(
        "[limit] this turn was parked on {limited}'s usage limit and the session has moved to \
         {here}; nothing it did was lost. Pick the work up where it stopped and carry on; do not \
         repeat what is already done."
    )
}

/// What else ends the park: `, or until a seat frees on a/b or c/d`. Empty with no queue.
fn queue_words(park: &LimitPark) -> String {
    park.seats.as_ref().map_or_else(String::new, |q| {
        format!(", or until a seat frees on {}", q.doors.join(" or "))
    })
}

/// The status row while parked: the reset and the two ways out of the wait.
fn parked_row(now_ms: u64, park: &LimitPark) -> String {
    let again = if park.until_ms < park.reset_ms {
        format!(
            ", asking again at {}",
            clock_words_from(now_ms, park.until_ms)
        )
    } else {
        String::new()
    };
    format!(
        "parked on {}'s limit until {}{again}{} - esc ends the turn, /models switches",
        park.model,
        clock_words_from(now_ms, park.reset_ms),
        queue_words(park)
    )
}

/// The park with no choice in it: `paused until 21:02:27 UTC`, or for a reset past the park's
/// bound, `limited until Thu 14:00:00 UTC, asking again at 03:22:29 UTC`.
fn park_words(now_ms: u64, park: &LimitPark) -> String {
    let queue = queue_words(park);
    if park.until_ms >= park.reset_ms {
        return format!(
            "paused until {}{queue}",
            clock_words_from(now_ms, park.until_ms)
        );
    }
    format!(
        "limited until {}, asking again at {}{queue}",
        clock_words_from(now_ms, park.reset_ms),
        clock_words_from(now_ms, park.until_ms)
    )
}

/// `s` in one line, cut to `n` bytes on a char boundary: a provider's body is prose with newlines
/// in it, and a warning carries one line.
pub(super) fn said_one_line(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.len() <= n {
        return flat;
    }
    let mut end = n;
    while !flat.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &flat[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_words_are_a_wall_clock_in_utc() {
        // 2026-11-07 21:02:27 UTC.
        assert_eq!(clock_words(1_794_085_347_000), "21:02:27 UTC");
        assert_eq!(clock_words(0), "00:00:00 UTC");
    }

    #[test]
    fn a_reset_beyond_a_day_names_its_day() {
        // 2026-11-07 21:02:27 UTC is a Saturday.
        let at = 1_794_085_347_000;
        assert_eq!(clock_words_from(at - 3_600_000, at), "21:02:27 UTC");
        assert_eq!(
            clock_words_from(at - 3 * 86_400_000, at),
            "Sat 21:02:27 UTC"
        );
        assert_eq!(
            clock_words_from(at - 20 * 86_400_000, at),
            "Sat 2026-11-07 21:02:27 UTC"
        );
    }

    #[test]
    fn the_limit_sentences_say_which_answer_was_taken() {
        let at = 1_794_085_347_000;
        let m45 = std::time::Duration::from_secs(45 * 60);
        assert_eq!(
            wait_words(at - 12 * 60_000, at, m45),
            "waiting 12m for the reset at 21:02:27 UTC (under wait_if_within 45m)"
        );
        assert_eq!(
            switch_words("glm", at - 3 * 86_400_000, at, m45, "deepseek"),
            "glm reset Sat 21:02:27 UTC is past wait_if_within 45m - on deepseek until then"
        );
        let mut park = LimitPark {
            until_ms: at,
            reset_ms: at,
            model: "glm".into(),
            said: String::new(),
            stated: true,
            seats: None,
        };
        assert_eq!(
            park_words(at - 3_600_000, &park),
            "paused until 21:02:27 UTC"
        );
        park.until_ms = at - 3 * 86_400_000 + 6 * 3_600_000;
        assert_eq!(
            park_words(at - 3 * 86_400_000, &park),
            "limited until Sat 21:02:27 UTC, asking again at 03:02:27 UTC"
        );
        park.until_ms = at;
        park.seats = Some(SeatQueue {
            doors: vec!["a/b".into(), "c/d".into()],
            ask_ms: 0,
        });
        assert_eq!(
            park_words(at - 3_600_000, &park),
            "paused until 21:02:27 UTC, or until a seat frees on a/b or c/d"
        );
    }

    #[test]
    fn a_providers_body_becomes_one_short_line() {
        assert_eq!(
            said_one_line("http 429: Usage limit\nreached for 5 hour.", 80),
            "http 429: Usage limit reached for 5 hour."
        );
        let cut = said_one_line(&"x".repeat(300), 40);
        assert!(cut.ends_with('…') && cut.len() <= 44, "{cut}");
    }
}
