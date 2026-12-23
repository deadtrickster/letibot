//! R735: the two placement-log rows only the harness can write — the request as the round was
//! decided, and the outcome as the turn closed. The log itself, its salt and its key rule live in
//! [`crate::placement`]; this file is only the reading of harness state.
//!
//! Both rows are named by the provider name of the door, never by an address, and both are gathered
//! only when the log is on: a box with no salt asks its server no question for a log it will not
//! write.

use crate::harness::{HarnessError, Reply};
use crate::placement::{self, Candidate};

impl crate::harness::Harness {
    /// One model request, said at the moment it was decided: the door is final, the seat has been
    /// had or overrun, and nothing of it has been sent yet. So the candidate list carries what the
    /// decision had, including this round's own seat reading — the same cached reading the seat
    /// check took a moment before, not a second question to the server.
    pub(crate) fn placement_request(&self, round: usize) {
        if !placement::on() {
            return;
        }
        // A session with no door in hand is a session that is not calling anybody: nothing to say.
        let Some(chosen) = self.provider.as_ref().map(|p| p.name()) else {
            return;
        };
        let here = self.model_name();
        let chain =
            crate::leticode_config::fallback_for(&self.cfg.fallback_for, &self.cfg.fallback, &here);
        let candidates = placement::candidate_doors(chosen, chain)
            .into_iter()
            .map(|door| {
                // `None` is honest and is written as null: the door states no `max_concurrent`, or
                // its server answers neither `/metrics` nor `/slots`.
                let seats = self.seat_numbers_for_name(&door);
                let tps = placement::recent_tps(&door);
                Candidate {
                    seats_taken: seats.map(|(taken, _)| taken),
                    seats_cap: seats.map(|(_, cap)| cap),
                    tps,
                    door,
                }
            })
            .collect();
        placement::request(placement::Request {
            session: &self.cfg.session_id,
            door: chosen,
            class: self.waiting.effective().word(),
            // The daemon's own count of the conversation: the number the decision was made with.
            // The provider's count of the prompt arrives with the answer, and is the outcome row's.
            ctx_tokens: self.session.prompt_len() as u64,
            round,
            candidates,
            in_fallback: self.in_fallback_continuation(),
        });
    }

    /// One turn closed: what the door answered with, and the one word for how the turn ended. The
    /// numbers are the meter's — this reads them, it never re-adds a turn.
    pub(crate) fn placement_turn_end(&self, out: Option<&Result<Reply, HarnessError>>) {
        // The same two guards `turn.end` keeps: no turn, no row.
        if out.is_none() || !self.meter.turn_ran() || !placement::on() {
            return;
        }
        let n = self.meter.placement_numbers();
        // The door the LAST round went to, not the one the turn began on: a turn that moved is an
        // outcome of the door that answered it, and that is the pairing a placement policy learns.
        let Some(door) = self.provider.as_ref().map(|p| p.name()) else {
            return;
        };
        let out = match out {
            Some(out) => out,
            None => return,
        };
        let fail = crate::instruments::turn_ending(out, n.finish.as_deref()).1;
        placement::outcome(placement::Outcome {
            session: &self.cfg.session_id,
            door,
            ttft_ms: n.ttft_ms,
            decode_tps: n.decode_tps,
            prompt_tokens: n.prompt_tokens,
            cached_tokens: n.cached_tokens,
            output_tokens: n.output_tokens,
            retries: n.retries,
            fail: fail.as_deref(),
        });
    }
}
