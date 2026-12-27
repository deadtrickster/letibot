//! A move onto a door whose window cannot hold the conversation folds it first, to fit that door.
//! The model being left writes the summary when it can still answer and its window holds the
//! work; otherwise the new door writes it in passes planned by its own count. When neither lands
//! the move is not made, and the session stays on the model it is on.

use super::*;

/// Who writes the fold a move needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writer {
    /// The model being left.
    Old,
    /// The model the move lands on.
    New,
}

impl Harness {
    /// The door `pc` names, built and not yet seated.
    pub(crate) fn built_door(
        &self,
        pc: &crate::config::ProviderConfig,
    ) -> Result<Box<dyn letibot_backend::MessagesBackend>, HarnessError> {
        crate::harness::open::build_provider(
            pc,
            self.cfg.providers_file.as_deref(),
            crate::harness::open::provider_notes(&self.hub),
            self.cfg.deadlines_for(Some(pc)),
            self.cfg.effort.as_deref(),
            Some(crate::harness::open::provider_refusals(&self.cfg)),
            self.cfg.image_budget_for(Some(pc)),
            // A switch is not a new conversation: the key stays this session's id, so a door we
            // host keeps the same cache across the switch.
            Some(self.cfg.session_id.as_str()),
            Some("agent"),
            self.waiting(),
            crate::harness::open::delta_turns(&self.cfg),
            Some(crate::kv_release::held_doors(&self.cfg)),
        )
        .map_err(HarnessError::Setup)
    }

    /// Fold this conversation to fit `pc`, whose `window` cannot hold its `resident` tokens and the
    /// turn after. `Ok` is the sentence the switch line opens with; `Err` means the move is not
    /// made, with both numbers. `refused` is a door that must not write the fold.
    pub(crate) fn fold_for_the_move(
        &mut self,
        pc: &crate::config::ProviderConfig,
        resident: u64,
        window: u64,
        refused: Option<&str>,
    ) -> Result<String, HarnessError> {
        let target = model_name_of(&Some(pc.clone()));
        let here = self.model_name();
        let mut failed: Vec<String> = Vec::new();
        for writer in [Writer::Old, Writer::New] {
            let name = match writer {
                Writer::Old => here.clone(),
                Writer::New => target.clone(),
            };
            let door = match writer {
                Writer::Old => {
                    if let Some(why) = self.old_door_cannot_write(window, refused) {
                        failed.push(format!("{name} did not write it: {why}"));
                        continue;
                    }
                    None
                }
                Writer::New => match self.built_door(pc) {
                    Ok(p) => Some((p, pc.clone())),
                    Err(e) => {
                        failed.push(format!("{name} could not be built: {e}"));
                        continue;
                    }
                },
            };
            match self.fold_on(door, window, &target) {
                Ok(()) => {}
                Err(e) => {
                    failed.push(format!("{name} could not fold it: {e}"));
                    continue;
                }
            }
            if self.too_small_for_it(pc).is_none() {
                self.move_fold_failed = false;
                let after = self.measure_resident().tokens;
                return Ok(format!(
                    "this conversation held about {resident} tokens, more than {target}'s \
                     {window}-token window holds with the turn after, so {name} folded it first: \
                     {resident} -> {after} tokens. "
                ));
            }
            let after = self.measure_resident().tokens;
            failed.push(format!(
                "{name} folded it to {after} tokens, still more than {window} holds with the \
                 turn after"
            ));
        }
        self.move_fold_failed = true;
        Err(HarnessError::Setup(format!(
            "{target} is not switched to: this conversation holds about {resident} tokens and \
             that model's window is {window}, which cannot hold it and the turn after, and the \
             fold that would fit it did not land. {}. This session stays on {here}.",
            failed.join("; ")
        )))
    }

    /// Why the model being left cannot write the fold for a `window`-token door: it is `refused`
    /// (the door this move escapes), it is limited, it is metered with no known window (no fold is
    /// planned without one), or its window is smaller than the target's.
    fn old_door_cannot_write(&self, window: u64, refused: Option<&str>) -> Option<String> {
        let here = self.model_name();
        if refused == Some(here.as_str()) {
            return Some("it refused the call this move escapes".into());
        }
        if self.limited_until(&here).is_some() {
            return Some("it is under a usage limit".into());
        }
        if self.provider.is_some() && self.cfg.planning_window().is_none() {
            return Some(
                "no context window is known for it, so no fold can be planned in it".into(),
            );
        }
        match self.cfg.context_window {
            Some(w) if w < window => Some(format!(
                "its {w}-token window is smaller than the {window} the fold is planned for"
            )),
            _ => None,
        }
    }

    /// One fold planned for a `window`-token door, written by `door` when given and by the door
    /// the session is on otherwise, reported as any compaction is: one `compacted` row. The session
    /// is on its own door again when this returns, whatever happened.
    fn fold_on(
        &mut self,
        door: Option<(
            Box<dyn letibot_backend::MessagesBackend>,
            crate::config::ProviderConfig,
        )>,
        window: u64,
        target: &str,
    ) -> Result<(), HarnessError> {
        let now = self.measure_resident();
        let unit = self.token_unit();
        let ledger_before = self.sent_len();
        let started = Instant::now();
        // A fold-timed switch waiting beside this one is not this fold's to take.
        let waiting = self.pending_switch.take();
        let window_was = self.cfg.context_window;
        let seated = door.map(|(p, pc)| {
            let scale = (self.cfg.ledger_scale, self.cfg.carried_scale.clone());
            self.carry_the_scale();
            self.cfg.ledger_scale = None;
            let backend = crate::harness::open::scoped_provider(
                p,
                self.picture_marks.clone(),
                Some(crate::harness::open::persist_marks(
                    self.cfg.store_at(),
                    self.cfg.session_id.clone(),
                )),
            );
            let provider = self.provider.replace(backend);
            let config = self.cfg.provider.replace(pc);
            (provider, config, scale)
        });
        self.cfg.context_window = Some(window);
        let writer = self.model_name();
        self.hub.warn(
            "compacting",
            format!(
                "{r} {unit} resident, more than {target}'s {window}-token window holds with the \
                 turn after, so {writer} folds it to fit before the move.",
                r = now.tokens
            ),
        );
        let out = self.compact_with(crate::wall::Fold::Ordinary);
        self.cfg.context_window = window_was;
        if let Some((provider, config, (ledger, carried))) = seated {
            self.provider = provider;
            self.cfg.provider = config;
            self.cfg.ledger_scale = ledger;
            self.cfg.carried_scale = carried;
        }
        self.pending_switch = waiting;
        let ok = out.is_ok();
        let stopped = out
            .as_ref()
            .err()
            .map(crate::harness::wall::compaction_failed_because);
        let out = match out {
            Ok(report) => {
                self.report_the_fold(
                    report,
                    now.tokens,
                    window,
                    crate::config::headroom_of(window),
                    unit,
                );
                Ok(())
            }
            Err(e) => Err(e),
        };
        self.meter_compaction(
            "switch",
            ok,
            started,
            (now.tokens, ledger_before, ledger_before),
            stopped,
        );
        out
    }
}
