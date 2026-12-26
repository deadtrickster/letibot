//! The one wait a session spends at its context wall, from the moment it met the wall to the token
//! that answered it. The hit is the row `window_full.ttft` is written from: answered by the next
//! live round's first token, or closed at the turn's end when no token came.

use std::time::Instant;

use super::Harness;

/// A session at its context wall: the origin of the wait, and what the folds between it and the
/// next token did. Stamped once - the first hit is the moment the session was blocked.
#[derive(Debug, Clone)]
pub(crate) struct WallHit {
    pub at: Instant,
    /// The wall clock beside [`WallHit::at`], which the row's `ts_ms` carries.
    pub ts_ms: u64,
    /// Which door met the wall: `pre-turn`, `mid-turn`, `round-stop`, `refused`, `cold-wake`.
    pub how: &'static str,
    /// The round index at the hit.
    pub round: u32,
    /// The resident count and the window, in the unit the line prints.
    pub resident: u64,
    pub window: u64,
    pub unit: String,
    /// The folds that ran between the hit and the next token: how many landed, how many failed, and
    /// how long they took together.
    pub folds_ok: u32,
    pub folds_failed: u32,
    pub fold_ms: u64,
}

impl Harness {
    /// Record a hit at the wall - the FIRST one is the origin of the wait, so a later hit while one
    /// is pending is the same wait seen again and changes nothing.
    pub(crate) fn hit_the_wall(
        &mut self,
        how: &'static str,
        round: usize,
        resident: u64,
        window: u64,
        unit: String,
    ) {
        if self.wall_hit.is_some() {
            return;
        }
        self.wall_hit = Some(WallHit {
            at: Instant::now(),
            ts_ms: letibot_metrics::now_ms(),
            how,
            round: round as u32,
            resident,
            window,
            unit,
            folds_ok: 0,
            folds_failed: 0,
            fold_ms: 0,
        });
    }

    /// Add a fold to the pending hit. Every door a fold runs through passes `meter_compaction`; a
    /// fold with no hit pending - the operator's `/compact`, a tidy with no wall - is not a wait.
    pub(crate) fn note_fold(&mut self, ok: bool, ms: u64) {
        let Some(hit) = self.wall_hit.as_mut() else {
            return;
        };
        match ok {
            true => hit.folds_ok += 1,
            false => hit.folds_failed += 1,
        }
        hit.fold_ms += ms;
    }

    /// The door's two words for the row: `provider/model` for a door, or the box's own server named
    /// by the model it answers as.
    fn door_words(&self) -> (String, String) {
        match &self.provider {
            Some(p) => (p.name().to_string(), p.model().to_string()),
            None => ("local".to_string(), self.cfg.model.clone()),
        }
    }

    /// Close the pending hit on the first token of a live round: `round_ttft` is the round's own
    /// time to first token, `upper_bound` when that was only known at the round's end.
    pub(crate) fn answer_the_wall_hit(
        &mut self,
        round: u32,
        turn_id: &str,
        round_ttft: u64,
        upper_bound: bool,
    ) {
        let Some(hit) = self.wall_hit.take() else {
            return;
        };
        let n1 = hit.at.elapsed().as_millis() as u64;
        let (provider, model) = self.door_words();
        crate::instruments::window_full_ttft(
            &self.cfg.session_id,
            &hit,
            "answered",
            turn_id,
            Some(round),
            n1,
            Some(round_ttft),
            upper_bound.then_some("round-end"),
            &provider,
            &model,
        );
    }

    /// Close the pending hit at a turn's end: the session was blocked that long and no token came.
    pub(crate) fn miss_the_wall_hit(&mut self, turn_id: &str) {
        let Some(hit) = self.wall_hit.take() else {
            return;
        };
        let n1 = hit.at.elapsed().as_millis() as u64;
        let (provider, model) = self.door_words();
        crate::instruments::window_full_ttft(
            &self.cfg.session_id,
            &hit,
            "unanswered",
            turn_id,
            Some(hit.round),
            n1,
            None,
            None,
            &provider,
            &model,
        );
    }
}
