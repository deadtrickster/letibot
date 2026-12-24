//! After a self-hosted door's restart window runs out: the turn ends with one notice, and the
//! session keeps a cheap watch for the door to answer again. A recovery files one notice that
//! offers `/retry` - one tap on a head - and never replays the old turn by itself.

use std::time::{Duration, Instant};

/// How often the after-turn watch probes a door that has not come back yet.
pub const PROBE_EVERY: Duration = Duration::from_secs(30);

/// One self-hosted door the session is waiting for, or watching after a turn ended on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Down {
    /// The authority the door was reached at, for the sentences.
    pub(crate) host: String,
    /// The provider's name, as `providers.toml` spells it.
    pub(crate) provider: String,
    /// The model the failed turn was on, `provider/model`.
    pub(crate) model: String,
    /// When the after-turn watch stops probing, Unix ms; zero while the turn is still waiting
    /// and once the offer has been filed.
    pub(crate) until_ms: u64,
    /// When the next probe is due, Unix ms.
    pub(crate) next_ms: u64,
    /// The recovery offer (`provider_back`) is filed and still stands: the next round that
    /// answers lifts it, and nothing is watched while it stands.
    pub(crate) offer: bool,
}

impl super::Harness {
    /// Record the door as down when the turn's wait begins. The after-turn watch is armed only
    /// when the window runs out, so a recovery inside the turn stays the turn's own business.
    pub(crate) fn note_door_down(&mut self, host: &str) {
        let provider = self
            .cfg
            .provider
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_default();
        self.provider_down = Some(Down {
            host: host.to_string(),
            provider,
            model: self.model_name(),
            until_ms: 0,
            next_ms: 0,
            offer: false,
        });
    }

    /// The door answered again - a round got an HTTP answer - so the wait's notice comes down
    /// once. A recovered retry is not a finding, and the count belongs to `metrics.db`.
    pub(crate) fn door_back(&mut self) {
        let Some(d) = self.provider_down.take() else {
            return;
        };
        self.hub.warn(
            "self_door_back",
            format!(
                "the model server for {} at {} answers again; the turn goes on.",
                d.provider, d.host
            ),
        );
    }

    /// The window ran out and the turn ended on the door: file the one ending notice and arm the
    /// after-turn watch for one more window.
    pub(crate) fn arm_comeback(&mut self, ending: &str) {
        let Some(d) = self.provider_down.as_mut() else {
            return;
        };
        if d.until_ms != 0 || d.offer {
            return;
        }
        let now = letibot_sessionlog::event::now_ms();
        let budget = self.cfg.self_door_restart_budget.as_millis() as u64;
        d.until_ms = now.saturating_add(budget);
        // Half the window at most, so a short window still gets a probe before it is spent.
        let every = PROBE_EVERY
            .min(Duration::from_millis(budget / 2))
            .max(Duration::from_secs(1));
        d.next_ms = now.saturating_add(every.as_millis() as u64);
        d.offer = false;
        self.hub.warn("self_door_down", ending.to_string());
    }

    /// When the after-turn watch next probes, for the idle clock. `None` while the turn is still
    /// waiting (no watch yet) or when nothing is down.
    pub(crate) fn comeback_due_at(&self) -> Option<Instant> {
        let d = self.provider_down.as_ref()?;
        if d.until_ms == 0 {
            return None;
        }
        let now = letibot_sessionlog::event::now_ms();
        let wait = d.next_ms.max(d.until_ms).saturating_sub(now);
        Some(Instant::now() + Duration::from_millis(wait))
    }

    /// Is the watch due now? The cheap question the idle pass asks before probing.
    pub(crate) fn comeback_due(&self) -> bool {
        let Some(d) = self.provider_down.as_ref() else {
            return false;
        };
        if d.until_ms == 0 || d.offer {
            return false;
        }
        let now = letibot_sessionlog::event::now_ms();
        now >= d.next_ms || now >= d.until_ms
    }

    /// One look at the after-turn watch from a caller that holds the harness directly: the idle
    /// pass's own question, answered `true` when the door answered and the offer was filed.
    #[doc(hidden)]
    pub fn watch_provider_back(&mut self) -> bool {
        self.comeback_due() && self.watch_comeback()
    }

    /// One idle-pass look at the watch. `true` when the door answered and the offer was filed.
    /// The watch never runs a turn: it only files the notice that offers `/retry`.
    pub(crate) fn watch_comeback(&mut self) -> bool {
        let Some(d) = self.provider_down.as_ref() else {
            return false;
        };
        if d.until_ms == 0 {
            return false;
        }
        let now = letibot_sessionlog::event::now_ms();
        if now < d.next_ms && now < d.until_ms {
            return false;
        }
        if now >= d.until_ms {
            // The watch is spent. The failed turn is still resumable by hand; nothing keeps
            // probing a door nobody is waiting for.
            self.provider_down = None;
            return false;
        }
        if !self.provider.as_deref().is_some_and(|p| p.answers_now()) {
            if let Some(d) = self.provider_down.as_mut() {
                d.next_ms = now.saturating_add(PROBE_EVERY.as_millis() as u64);
            }
            return false;
        }
        let Some(d) = self.provider_down.as_mut() else {
            return false;
        };
        let said = format!(
            "the model server for {} at {} answers again",
            d.provider, d.host
        );
        // The offer stands until a round answers (the lift) or a new wait replaces it.
        d.until_ms = 0;
        d.next_ms = 0;
        d.offer = true;
        self.hub.warn("provider_back", said);
        true
    }
}
