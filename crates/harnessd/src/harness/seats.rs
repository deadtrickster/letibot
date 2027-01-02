//! The seats a model server has, and what this session does when they are all working.
//!
//! `max_concurrent = N` on a `[provider.<name>]` is a promise about a MACHINE, not about this
//! daemon: a fleet is several hosts driving one llama-server, and only the server knows how many of
//! its requests are working. The reading — the `/metrics` gauges, the `/props` cap, the `/slots`
//! fallback — its cache and the said-once rule are [`letibot_provider::seats`]; this is the three
//! decisions a session takes from it — an automatic MOVE onto a full door (a `[fallback]`, a limit's
//! way back) is refused with the numbers and a full door is skipped as a `[fallback]` candidate,
//! an explicit switch always applies and its answer says the round waits for a seat (the operator's
//! ruling, 2027-01-02: "revert it, if i told it to switch it must switch"), and a round on a full
//! door waits, said, until a seat frees or the bound is spent.
//!
//! `Harness::open` is deliberately NOT guarded: that path is also the resume path, and refusing a
//! resume would strand a stored session that nothing can move. A spawn onto a full box reaches the
//! round wait instead, where the person driving the session can see why it has not started.

use std::time::{Duration, Instant};

use super::deliveries::human_secs;
use super::turns::Waited;
use super::*;
use letibot_provider::seats::Reading;

/// How long a round waits for a seat before it goes into a full server anyway: long enough for a
/// fold's prefill to clear a small box, short enough that one stale reading cannot hold a session
/// for an hour.
const WAIT_BOUND: Duration = Duration::from_secs(600);

/// The beat the wait asks on. It must be LONGER than the provider module's cache window (2 s), or
/// every beat re-reads the same cached answer and the wait never notices a seat that freed.
const PROBE_BEAT: Duration = Duration::from_secs(3);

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

/// The seat limit `pc`'s door states and the address to ask for it. `None` when the door states no
/// limit — today's behaviour — or has no http address the server could be asked at.
pub(crate) fn seat_limit_of(
    pc: &crate::config::ProviderConfig,
    file: Option<&std::path::Path>,
) -> Option<(String, usize)> {
    let limit = letibot_provider::registry::max_concurrent(&pc.name, file)?;
    // The door's own address, from the same file the limit came from: two doors behind one server
    // share one reading, and a door's `url =` is what its sessions actually post to.
    let url = letibot_provider::registry::lookup(&pc.name, file).ok()?.url;
    Some((url.to_string(), limit))
}

/// What the server at `url` says about its seats, saying once per address the sentence a mute server
/// deserves: a stated limit nobody will answer questions about is not enforced.
fn seat_reading(hub: &Hub, url: &str, door: &str, limit: usize) -> Reading {
    let reading = letibot_provider::seats::seats(url);
    if matches!(reading, Reading::Unknown) && letibot_provider::seats::first_saying_unknown(url) {
        hub.warn(
            "model_seat_unknown",
            format!(
                "`{door}` states `max_concurrent = {limit}` but answers neither its `/metrics` \
                 gauges nor its `/slots`, so its seats are not counted and rounds go to it as they \
                 always did"
            ),
        );
    }
    reading
}

/// The seat count with THIS BOX folded in: a cached reading cannot make this box's own open
/// requests disappear, and the larger of the two is what every refusal and wait is read with.
fn seat_taken(url: &str, reading: Reading, limit: usize) -> (usize, usize) {
    let capacity = reading.capacity_at(limit).unwrap_or(limit);
    let taken = reading
        .taken()
        .unwrap_or(0)
        .max(letibot_provider::seats::held(url));
    (taken, capacity)
}

/// Why a MOVE onto `choice` would land on a full door, if it would: `(taken, capacity)`. The door
/// the session is already on is exempt (a rebuild is not a move), and `None` is `local`. Free of
/// `Harness` so `switch_ask::line_to_promise` checks the door where the line is answered.
pub(crate) fn move_refused(
    choice: Option<&crate::config::ProviderConfig>,
    now: &str,
    file: Option<&std::path::Path>,
    hub: &Hub,
) -> Option<(usize, usize)> {
    let pc = choice?;
    if crate::harness::models::model_name_of(&Some(pc.clone())) == now {
        return None;
    }
    let (url, limit) = seat_limit_of(pc, file)?;
    let reading = seat_reading(hub, &url, &pc.name, limit);
    let (taken, capacity) = seat_taken(&url, reading, limit);
    (taken >= capacity).then_some((taken, capacity))
}

/// The same question in the form a `/models` name spells it: a door named, no `ProviderConfig` yet.
/// Free of `Harness` so an answer composed where the ask is taken reads the door the move will.
pub(crate) fn move_refused_by_name(
    name: &str,
    now: &str,
    file: Option<&std::path::Path>,
    hub: &Hub,
) -> Option<(usize, usize)> {
    let (provider, model) = crate::slash::split_model_name(name);
    let pc = crate::config::ProviderConfig {
        name: provider,
        model,
        ..Default::default()
    };
    move_refused(Some(&pc), now, file, hub)
}

/// What an explicit switch's answer adds when its target door is full: the switch stands anyway and
/// the round waits for a seat there.
pub(crate) fn seat_wait_clause(busy: usize, capacity: usize) -> String {
    format!("it is {busy}/{capacity} busy now, the turn waits for a seat")
}

/// The `model_seat_full` line: the numbers, and what the door's key is.
pub(crate) fn seat_full_warn(target: &str, busy: usize, capacity: usize) -> String {
    format!(
        "{target} is not switched to: all {capacity} of its seats are working \
         ({busy}/{capacity} busy on the server)"
    )
}

/// The refusal a caller reads: the numbers and what to do instead.
pub(crate) fn seat_full_said(target: &str, busy: usize, capacity: usize) -> String {
    format!(
        "{}, and the move would queue inside it where nothing about it reaches this session. \
         Nothing changed. `/models` names a door with a seat free, a `[fallback]` list moves this \
         session there by itself, or asking again in a moment takes it when one frees.",
        seat_full_warn(target, busy, capacity)
    )
}

impl Harness {
    /// The seat limit `pc`'s door states and the address to ask for it.
    pub(crate) fn seat_limit_of(
        &self,
        pc: &crate::config::ProviderConfig,
    ) -> Option<(String, usize)> {
        seat_limit_of(pc, self.cfg.providers_file.as_deref())
    }

    /// What the server at `url` says about its seats.
    fn seat_reading(&self, url: &str, door: &str, limit: usize) -> Reading {
        seat_reading(&self.hub, url, door, limit)
    }

    /// The seat count with THIS BOX folded in.
    fn seat_taken(&self, url: &str, reading: Reading, limit: usize) -> (usize, usize) {
        seat_taken(url, reading, limit)
    }

    /// Why a MOVE onto `pc` would land on a full door, if it would.
    pub(crate) fn no_seat_for(&self, pc: &crate::config::ProviderConfig) -> Option<(usize, usize)> {
        move_refused(
            Some(pc),
            &self.model_name(),
            self.cfg.providers_file.as_deref(),
            &self.hub,
        )
    }

    /// The same question in the form a `[fallback]` list spells it: a `/models` name, no door yet.
    pub(crate) fn no_seat_for_by_name(&self, name: &str) -> Option<(usize, usize)> {
        move_refused_by_name(
            name,
            &self.model_name(),
            self.cfg.providers_file.as_deref(),
            &self.hub,
        )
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
    /// seat is the SERVER's to hand out: this box is rarely its only driver, which is the whole
    /// reason the key exists. But the key's promise is about THIS box, so the box's own open
    /// requests are folded into every number below — a door full of this daemon's own work is
    /// full for it, whatever the reading says, and the overrun arm never sends past the box's
    /// own cap.
    pub(crate) fn wait_for_a_seat(&mut self) -> Result<SeatWait, HarnessError> {
        let Some(pc) = self.cfg.provider.clone() else {
            // The daemon's own server: this box is its only driver, and its queue is `queue_wait`.
            return Ok(SeatWait::Free);
        };
        let Some((url, limit)) = self.seat_limit_of(&pc) else {
            return Ok(SeatWait::Free);
        };
        let door = pc.name.clone();
        let first = self.seat_reading(&url, &door, limit);
        let (busy, capacity) = self.seat_taken(&url, first, limit);
        if busy < capacity {
            return Ok(SeatWait::Free);
        }
        self.hub.warn(
            "model_seat_wait",
            format!("waiting for a seat on `{door}` ({busy}/{capacity} busy)"),
        );
        let until = Instant::now() + WAIT_BOUND;
        // Whether the "the full door is this box's own work" line has been said: the wait past
        // the bound is one sentence, not one per beat.
        let mut said_box = false;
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
            let (busy, capacity) = self.seat_taken(&url, reading, limit);
            if busy < capacity {
                return Ok(SeatWait::Free);
            }
            if Instant::now() >= until {
                if letibot_provider::seats::held(&url) >= capacity {
                    // The full door is THIS box: all `capacity` seats its key allows are requests
                    // this daemon is still holding, and sending now is the overrun this wait
                    // exists to prevent — the request gate inside the door would wait anyway, and
                    // a round sent blind would only be the seventh line in the server's queue
                    // with a promise already broken. The held requests carry their own deadlines,
                    // so this wait ends with the slowest of them.
                    if !said_box {
                        said_box = true;
                        self.hub.warn(
                            "model_seat_wait",
                            format!(
                                "`{door}` is full of this box's own work: all {capacity} seats \
                                 its key allows are requests this daemon is still holding. The \
                                 round waits for one to come back rather than overrun its own \
                                 cap; nothing is sent blind.",
                            ),
                        );
                    }
                } else {
                    self.hub.warn(
                        "model_seat_overrun",
                        format!(
                            "no seat freed on `{door}` in {} and all {capacity} are still working: \
                             the round is sent anyway and queues inside the server \
                             ({busy}/{capacity} busy)",
                            human_secs(WAIT_BOUND.as_millis() as u64)
                        ),
                    );
                    return Ok(SeatWait::Overran);
                }
            }
        }
    }
}
