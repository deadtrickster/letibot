//! After a self-hosted door's restart window runs out: the turn ends with one notice, and the
//! session keeps a cheap watch for the door to answer again. A recovery files one notice that
//! offers `/retry` - one tap on a head - and never replays the old turn by itself.

use std::time::{Duration, Instant};

/// How often the after-turn watch probes a door that has not come back yet.
pub const PROBE_EVERY: Duration = Duration::from_secs(30);

/// The provider-trouble notices still standing, by the door they are about: which sessions hold
/// one. Shared by every harness on the daemon, so a request or a probe that answers in one session
/// lifts the notice in all of them.
#[derive(Default)]
pub struct ProviderTroubles {
    by_door: std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
}

impl ProviderTroubles {
    /// Note that `session` holds a provider-trouble notice for `door`.
    pub fn note(&self, door: &str, session: &str) {
        let mut g = self.by_door.lock().unwrap_or_else(|e| e.into_inner());
        let list = g.entry(door.to_string()).or_default();
        if !list.iter().any(|s| s == session) {
            list.push(session.to_string());
        }
    }

    /// Take every session that held a notice for `door`: it answered, so the lift is owed to each.
    pub fn take(&self, door: &str) -> Vec<String> {
        self.by_door
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(door)
            .unwrap_or_default()
    }
}

/// The warning codes a chat head holds as a standing provider trouble, and the ones that take the
/// standing notice down. The daemon's copy of `bridge::head_api::notices`' mapping: the daemon has
/// to know whether a session has a notice to lift before it lifts it.
fn notice_stands(code: &str) -> bool {
    matches!(
        code,
        "endpoint_refused"
            | "provider_quota"
            | "model_endpoint_retry"
            | "model_fallback"
            | "limit_park"
            | "self_door_waiting"
            | "self_door_down"
            | "provider_back"
    )
}

fn notice_lifts(code: &str) -> bool {
    matches!(
        code,
        "provider_answered" | "self_door_back" | "limit_resumed" | "limit_returned"
    )
}

/// The newest warning in `warnings` a head draws as a notice: `Some` while that notice is a
/// trouble still standing, `None` when the newest notice fact is a lift or nothing was said.
fn standing_trouble(
    warnings: &[letibot_sessionlog::view::Warned],
) -> Option<&letibot_sessionlog::view::Warned> {
    for w in warnings.iter().rev() {
        if notice_stands(&w.code) {
            return Some(w);
        }
        if notice_lifts(&w.code) {
            return None;
        }
    }
    None
}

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
    /// once, and every session on this door that holds a trouble notice gets its lift. A recovered
    /// retry is not a finding, and the count belongs to `metrics.db`.
    pub(crate) fn door_back(&mut self) {
        let waited = self.provider_down.take();
        if let Some(d) = &waited {
            self.hub.warn(
                "self_door_back",
                format!(
                    "the model server for {} at {} answers again; the turn goes on.",
                    d.provider, d.host
                ),
            );
        }
        // The wait's own lift takes this session's notice down; every other session on the door
        // is lifted here too, and this one is skipped so it is not said twice.
        self.lift_provider_trouble(waited.is_none());
    }

    /// The door this session's provider talks to, as `name@authority`: the key a provider trouble
    /// is filed under, so two sessions on the same door are one fact.
    fn door_key(&self) -> Option<String> {
        let p = self.provider.as_deref()?;
        Some(format!("{}@{}", p.name(), p.authority()))
    }

    /// A provider-trouble notice was just filed on this session's hub: note it, so the next answer
    /// from the same door - here or in another session - lifts it.
    pub(crate) fn note_provider_trouble(&mut self) {
        if let Some(door) = self.door_key() {
            self.provider_troubles.note(&door, &self.cfg.session_id);
        }
    }

    /// At open: a notice a dead daemon left standing is in this hub's view already (the durable
    /// warnings are replayed into it), and it is this session's trouble until an answer lifts it.
    pub(crate) fn seed_provider_trouble(&mut self) {
        if standing_trouble(&self.hub.warnings()).is_some() {
            self.note_provider_trouble();
        }
    }

    /// The door answered - a request or a probe. Every session holding a provider-trouble notice
    /// for it gets the one lift; `own` is false when this session's own notice was just lifted by
    /// `self_door_back`, so it is not said twice.
    pub(crate) fn lift_provider_trouble(&mut self, own: bool) {
        let Some(door) = self.door_key() else {
            return;
        };
        let sessions = self.provider_troubles.take(&door);
        if sessions.is_empty() {
            return;
        }
        let (name, host) = door.split_once('@').unwrap_or((door.as_str(), ""));
        let said =
            format!("the provider {name} at {host} answers again; the trouble notice comes down.");
        for id in sessions {
            let hub = if id == self.cfg.session_id {
                if !own {
                    continue;
                }
                self.hub.clone()
            } else {
                let peer = self
                    .hub
                    .peer_hubs()
                    .into_iter()
                    .find(|h| h.session_id() == id);
                match peer {
                    Some(h) => h,
                    // Closed: its notice is lifted by the seed when it opens again.
                    None => continue,
                }
            };
            if standing_trouble(&hub.warnings()).is_some() {
                hub.warn("provider_answered", said.clone());
            }
        }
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
        self.note_provider_trouble();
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
        // The offer stands here until a round answers; every other session on the door is lifted
        // now, since the probe that just answered is proof for it too.
        self.note_provider_trouble();
        self.lift_provider_trouble(false);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::view::Warned;

    fn w(code: &str) -> Warned {
        Warned {
            code: code.into(),
            detail: String::new(),
            ts: 1,
        }
    }

    /// The newest warning a head would draw as a notice decides whether a trouble still stands.
    #[test]
    fn the_newest_notice_fact_decides_whether_a_trouble_stands() {
        assert!(standing_trouble(&[]).is_none());
        assert_eq!(
            standing_trouble(&[w("endpoint_refused")]).unwrap().code,
            "endpoint_refused"
        );
        assert!(
            standing_trouble(&[w("endpoint_refused"), w("provider_answered")]).is_none(),
            "the lift takes the trouble down"
        );
        assert!(
            standing_trouble(&[w("provider_answered"), w("endpoint_refused")]).is_some(),
            "a trouble after the lift stands again"
        );
        assert!(
            standing_trouble(&[w("endpoint_refused"), w("model_fallback_skip")]).is_some(),
            "a skipped name says nothing about the standing trouble"
        );
        assert!(
            standing_trouble(&[w("endpoint_refused"), w("turn_failed")]).is_some(),
            "the turn's own failure is not a lift"
        );
        assert!(
            standing_trouble(&[w("self_door_waiting"), w("self_door_back")]).is_none(),
            "the self door's own lift is a lift"
        );
    }

    /// One door key, every session on it, taken once.
    #[test]
    fn a_door_is_one_key_across_sessions() {
        let t = ProviderTroubles::default();
        t.note("selfy@127.0.0.1:8080", "s-1");
        t.note("selfy@127.0.0.1:8080", "s-2");
        t.note("selfy@127.0.0.1:8080", "s-1");
        assert_eq!(
            t.take("selfy@127.0.0.1:8080"),
            vec!["s-1".to_string(), "s-2".to_string()]
        );
        assert!(t.take("selfy@127.0.0.1:8080").is_empty(), "taken once");
    }
}
