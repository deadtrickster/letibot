//! The seats a model server has, and what this session does when they are all working.
//!
//! `max_concurrent = N` on a `[provider.<name>]` is a promise about a MACHINE, not about this
//! daemon: a fleet is several hosts driving one llama-server, and only the server knows how many of
//! its requests are working. The reading — the `/metrics` gauges, the `/props` cap, the `/slots`
//! fallback — its cache and the said-once rule are [`letibot_provider::seats`]; this is the three
//! decisions a session takes from it — a MOVE onto a full door is refused with the numbers, a full
//! door is skipped as a `[fallback]` candidate, and a round already on one waits, said, until a
//! seat frees or the bound is spent.
//!
//! `Harness::open` is deliberately NOT guarded: that path is also the resume path, and refusing a
//! resume would strand a stored session that nothing can move. A spawn onto a full box reaches the
//! round wait instead, where the person driving the session can see why it has not started.

use std::time::{Duration, Instant};

use super::deliveries::human_secs;
use super::turns::Waited;
use super::*;
use letibot_provider::door_hold;
use letibot_provider::seats::Reading;

/// How long a round waits for a seat before it goes into a full server anyway: long enough for a
/// fold's prefill to clear a small box, short enough that one stale reading cannot hold a session
/// for an hour.
const WAIT_BOUND: Duration = Duration::from_secs(600);

/// The beat the wait asks on. It must be LONGER than the provider module's cache window (2 s), or
/// every beat re-reads the same cached answer and the wait never notices a seat that freed.
const PROBE_BEAT: Duration = Duration::from_secs(3);

/// How often a held round reads the hold again.
const HOLD_BEAT: Duration = Duration::from_millis(250);

/// How long after a hold ended a round waits for the ones queued before it: a live daemon that does
/// not move must not hold the line.
const LINE_BOUND: Duration = Duration::from_secs(30);

/// What a wait for a seat ended on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeatWait {
    /// A seat was free, or came free: send the round.
    Free,
    /// The bound ran out with the door still full, and the round is sent anyway — said, not silent.
    Overran,
    /// A head command moved the session during the wait: re-run the round's checks on the new door.
    Reask,
    /// A person stopped the turn; the caller does the whole stop, as the retry ladder's arm does.
    Stopped,
}

impl Harness {
    /// The seat limit `pc`'s door states and the address to ask for it. `None` when the door states
    /// no limit — today's behaviour — or has no http address the server could be asked at.
    fn seat_limit_of(&self, pc: &crate::config::ProviderConfig) -> Option<(String, usize)> {
        let file = self.cfg.providers_file.as_deref();
        let limit = letibot_provider::registry::max_concurrent(&pc.name, file)?;
        // The door's own address, from the same file the limit came from: two doors behind one
        // server share one reading, and a door's `url =` is what its sessions actually post to.
        let url = letibot_provider::registry::lookup(&pc.name, file).ok()?.url;
        Some((url.to_string(), limit))
    }

    /// What the server at `url` says about its seats, saying once per address the sentence a mute
    /// server deserves: a stated limit nobody will answer questions about is not enforced.
    fn seat_reading(&self, url: &str, door: &str, limit: usize) -> Reading {
        let reading = letibot_provider::seats::seats(url);
        if matches!(reading, Reading::Unknown) && letibot_provider::seats::first_saying_unknown(url)
        {
            self.hub.warn(
                "model_seat_unknown",
                format!(
                    "`{door}` states `max_concurrent = {limit}` but answers neither its `/metrics` \
                     gauges nor its `/slots`, so its seats are not counted and rounds go to it as \
                     they always did"
                ),
            );
        }
        reading
    }

    /// Why a round would find every seat on `pc` working, if it would: `(taken, capacity)`, where
    /// capacity is the key capped by `/props` `parallel_max` when the server publishes one, and the
    /// smaller of the key and the slot list on the `/slots` fallback.
    fn full_reading(&self, pc: &crate::config::ProviderConfig) -> Option<(usize, usize)> {
        let (url, limit) = self.seat_limit_of(pc)?;
        let reading = self.seat_reading(&url, &pc.name, limit);
        reading
            .full_at(limit)
            .then(|| reading.numbers(limit))
            .flatten()
    }

    /// Why a MOVE onto `pc` would land on a full door, if it would. The door this session is already
    /// on is exempt — the rule for the same shape: that is a rebuild and not a move, and
    /// refusing it would strand the session on the door it is already sitting in.
    pub(crate) fn no_seat_for(&self, pc: &crate::config::ProviderConfig) -> Option<(usize, usize)> {
        if crate::harness::models::model_name_of(&Some(pc.clone())) == self.model_name() {
            return None;
        }
        self.full_reading(pc)
    }

    /// The same question in the form a `[fallback]` list spells it: a `/models` name, no door yet.
    pub(crate) fn no_seat_for_by_name(&self, name: &str) -> Option<(usize, usize)> {
        let (provider, model) = crate::slash::split_model_name(name);
        self.no_seat_for(&crate::config::ProviderConfig {
            name: provider,
            model,
            ..Default::default()
        })
    }

    /// What the server says about one door's seats, WITHOUT the exemption a move gets: `(taken,
    /// capacity)` for the door this session is already on included. That exemption is a rule about
    /// refusing a MOVE; a record of what the round knew has to say the number even when it is the
    /// door the round is sitting in. `None` is the door that states no `max_concurrent`, or
    /// answers neither `/metrics` nor `/slots`.
    pub(crate) fn seat_numbers_for_name(&self, name: &str) -> Option<(usize, usize)> {
        let (provider, model) = crate::slash::split_model_name(name);
        let pc = crate::config::ProviderConfig {
            name: provider,
            model,
            ..Default::default()
        };
        let (url, limit) = self.seat_limit_of(&pc)?;
        // `numbers`, not `full_reading`: the question is how many seats, not whether to refuse.
        self.seat_reading(&url, &pc.name, limit).numbers(limit)
    }

    /// The round's own wait, asked just before it goes out, on the door this session is on now. A
    /// seat is the SERVER's to hand out: this box's own count of its sessions would miss every
    /// other host driving the same machine, which is the whole reason the key exists.
    pub(crate) fn wait_for_a_seat(&mut self) -> Result<SeatWait, HarnessError> {
        // The hold first: a seat read before a long wait says nothing about the door after it.
        let held = self.wait_out_a_hold()?;
        if matches!(held, SeatWait::Reask | SeatWait::Stopped) {
            return Ok(held);
        }
        Ok(match self.wait_for_a_free_seat()? {
            SeatWait::Free => held,
            other => other,
        })
    }

    /// Wait while this session's door is held (`docs/door-hold.md`), then for the rounds that were
    /// queued on it first.
    pub(crate) fn wait_out_a_hold(&mut self) -> Result<SeatWait, HarnessError> {
        let Some(root) = door_hold::root() else {
            return Ok(SeatWait::Free);
        };
        let door = self.held_as();
        let Some(mut hold) = door_hold::standing(&root, &door) else {
            return Ok(SeatWait::Free);
        };
        // Without a place the round still waits; only its turn in the line is lost.
        let place = door_hold::Place::take(&root, &door)
            .inspect_err(|e| {
                eprintln!(
                    "  {}: no place in the line for `{door}`: {e}",
                    self.cfg.session_id
                )
            })
            .ok();
        self.say_held(&hold);
        let mut over: Option<Instant> = None;
        loop {
            if let Some(now) = door_hold::standing(&root, &door) {
                over = None;
                if now != hold {
                    self.say_held(&now);
                    hold = now;
                }
            } else {
                let since = *over.get_or_insert_with(Instant::now);
                let first = place.as_ref().is_none_or(|p| p.ahead() == 0);
                if first || since.elapsed() >= LINE_BOUND {
                    if door_hold::now_ms() < hold.until_ms {
                        return Ok(SeatWait::Free);
                    }
                    self.hub.warn(
                        "model_seat_overrun",
                        format!(
                            "`{door}` was not released by {} before the hold ran out: the round \
                             is sent",
                            hold.by
                        ),
                    );
                    return Ok(SeatWait::Overran);
                }
            }
            match self.wait_through_retry(HOLD_BEAT) {
                Waited::Interrupted => return Ok(SeatWait::Stopped),
                Waited::Closed => {
                    return Err(HarnessError::SeatWait {
                        said: format!(
                            "the session closed while the round waited for the hold on `{door}`; \
                             nothing was sent"
                        ),
                    });
                }
                Waited::Reask => return Ok(SeatWait::Reask),
                Waited::Out => {}
            }
        }
    }

    /// Whether this session's door is held now, for a fold that can wait for the next round.
    pub(crate) fn door_is_held(&self) -> bool {
        door_hold::root().is_some_and(|root| {
            let door = self.held_as();
            door_hold::standing(&root, &door).is_some()
        })
    }

    /// The name this session's door is held under.
    fn held_as(&self) -> String {
        door_hold::door_of(
            self.cfg.provider.as_ref().map(|p| p.name.as_str()),
            self.cfg.providers_file.as_deref(),
        )
    }

    fn say_held(&self, hold: &door_hold::Hold) {
        let why = match hold.why.as_str() {
            "" => String::new(),
            why => format!(" ({why})"),
        };
        self.hub.warn(
            "model_seat_wait",
            format!(
                "`{}` is held by {}{why}: this round waits for the release, at most {}",
                hold.door,
                hold.by,
                human_secs(hold.left(door_hold::now_ms()).as_millis() as u64)
            ),
        );
    }

    /// The seat half of [`Harness::wait_for_a_seat`].
    fn wait_for_a_free_seat(&mut self) -> Result<SeatWait, HarnessError> {
        let Some(pc) = self.cfg.provider.clone() else {
            // The daemon's own server: this box is its only driver, and its queue is `queue_wait`.
            return Ok(SeatWait::Free);
        };
        let Some((url, limit)) = self.seat_limit_of(&pc) else {
            return Ok(SeatWait::Free);
        };
        let door = pc.name.clone();
        let first = self.seat_reading(&url, &door, limit);
        if !first.full_at(limit) {
            return Ok(SeatWait::Free);
        }
        let (busy, capacity) = first.numbers(limit).unwrap_or((limit, limit));
        self.hub.warn(
            "model_seat_wait",
            format!("waiting for a seat on `{door}` ({busy}/{capacity} busy)"),
        );
        let until = Instant::now() + WAIT_BOUND;
        loop {
            match self.wait_through_retry(PROBE_BEAT) {
                // The stop is the news and the round was never sent: the caller does the whole
                // stop, since the turn's ending is published from its own fields.
                Waited::Interrupted => return Ok(SeatWait::Stopped),
                Waited::Closed => {
                    return Err(HarnessError::SeatWait {
                        said: format!(
                            "the session closed while the round waited for a seat on `{door}` \
                             ({busy}/{capacity} busy); nothing was sent"
                        ),
                    });
                }
                // A head command moved the session: the new door's seats are a different question,
                // and the round is asked again from the top rather than waiting out this bound.
                Waited::Reask => return Ok(SeatWait::Reask),
                Waited::Out => {}
            }
            let reading = self.seat_reading(&url, &door, limit);
            if !reading.full_at(limit) {
                return Ok(SeatWait::Free);
            }
            if Instant::now() >= until {
                let (busy, capacity) = reading.numbers(limit).unwrap_or((limit, limit));
                self.hub.warn(
                    "model_seat_overrun",
                    format!(
                        "no seat freed on `{door}` in {} and all {capacity} are still working: the \
                         round is sent anyway and queues inside the server ({busy}/{capacity} busy)",
                        human_secs(WAIT_BOUND.as_millis() as u64)
                    ),
                );
                return Ok(SeatWait::Overran);
            }
        }
    }
}
