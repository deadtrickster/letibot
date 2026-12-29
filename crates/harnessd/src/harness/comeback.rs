//! A server of ours that is out: what counts as out, and what a turn becomes when the restart
//! window runs out. It is parked, not failed - the park of [`super::limit`] with a door on it - and
//! the session's own idle clock probes the door and takes the turn up once it answers.

use super::limit::LimitPark;
use std::time::Duration;

/// How often a parked session probes a door that has not come back yet.
pub const PROBE_EVERY: Duration = Duration::from_secs(10);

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

/// The warning codes a session holds as a provider trouble a door's answer lifts, and the ones
/// that lift it. The daemon's copy of the door family in `letibot_sessionlog::notice`'s model: a
/// limit line is not one of them - the limit's own events close it, not the door answering.
fn notice_stands(code: &str) -> bool {
    matches!(
        code,
        "endpoint_refused"
            | "provider_quota"
            | "model_endpoint_retry"
            | "self_door_waiting"
            | "self_door_down"
            | "provider_back"
    )
}

fn notice_lifts(code: &str) -> bool {
    matches!(code, "provider_answered" | "self_door_back")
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

/// One self-hosted door a running turn is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Down {
    /// The authority the door was reached at, for the sentences.
    pub(crate) host: String,
    /// The provider's name, as `providers.toml` spells it.
    pub(crate) provider: String,
}

impl super::Harness {
    /// Record the door as down when the turn's wait begins.
    pub(crate) fn note_door_down(&mut self, host: &str) {
        let provider = self
            .cfg
            .provider
            .as_ref()
            .map_or_else(|| self.model_name(), |p| p.name.clone());
        self.provider_down = Some(Down {
            host: host.to_string(),
            provider,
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

    /// Whether this session's own server answers a cheap health probe now.
    pub(crate) fn the_door_answers(&self) -> bool {
        door_answers(self.provider.as_deref(), &self.cfg)
    }

    /// Whether a failure that names no restart is one all the same: nothing usable came back, and
    /// the server does not answer its health either.
    pub(crate) fn the_door_is_out(&self, e: &letibot_turn::HttpError) -> bool {
        nothing_usable(e) && !self.the_door_answers()
    }

    /// The restart window ran out: park the turn on the door and say it once. The session probes it
    /// from its idle clock and takes the turn up again by itself ([`Self::take_a_due_park`]).
    pub(crate) fn park_on_the_door(&mut self, host: &str, said: &str) {
        self.provider_down = None;
        self.park_on_a_door(host, said, self.door_probe_gap());
        self.note_provider_trouble();
    }

    /// Park the turn on `host`, looked at again after `wait`.
    pub(crate) fn park_on_a_door(&mut self, host: &str, said: &str, wait: Duration) {
        let at = self.limit_now_ms().saturating_add(wait.as_millis() as u64);
        self.limit_park = Some(LimitPark {
            until_ms: at,
            reset_ms: at,
            model: self.model_name(),
            said: said.to_string(),
            stated: false,
            door: Some(host.to_string()),
        });
        self.save_limit_state();
        self.write_limit_row(Some(door_row(host)));
        self.hub.warn("self_door_down", said.to_string());
    }

    /// Half the window at most, so a short window is probed inside its own length.
    fn door_probe_gap(&self) -> Duration {
        PROBE_EVERY
            .min(self.cfg.self_door_restart_budget / 2)
            .max(Duration::from_secs(1))
    }

    /// Probe the door this session is parked on. `true` lifts the park: the turn may go out.
    pub(crate) fn the_parked_door_is_back(&mut self) -> bool {
        if !self.the_door_answers() {
            let gap = self.door_probe_gap().as_millis() as u64;
            let at = self.limit_now_ms().saturating_add(gap);
            // In memory only: a store write every probe of a long outage buys nothing.
            if let Some(p) = self.limit_park.as_mut() {
                p.until_ms = at;
                p.reset_ms = at;
            }
            return false;
        }
        if let Some(park) = self.lift_the_park() {
            self.hub.warn(
                "self_door_back",
                format!(
                    "the model server for {} at {} answers again; the turn it stopped goes on.",
                    park.model,
                    park.door.as_deref().unwrap_or_default()
                ),
            );
        }
        self.lift_provider_trouble(false);
        true
    }

    /// A round asked for while the turn is parked on a door that is still out: the park's own words,
    /// and nothing is sent. The prompt is a row already, so the resumed turn answers it.
    pub(crate) fn still_parked_on_the_door(&mut self) -> Option<String> {
        let said = self
            .limit_park
            .as_ref()
            .filter(|p| p.door.is_some())?
            .said
            .clone();
        (!self.the_parked_door_is_back()).then_some(said)
    }
}

/// Whether this session's model server is one of ours: a provider marked self-hosted, or the local
/// endpoint, which is what a session with no backend seated talks to.
pub(crate) fn is_our_door(
    provider: Option<&dyn letibot_backend::MessagesBackend>,
    cfg: &crate::config::Config,
) -> bool {
    match &cfg.provider {
        Some(p) => p.self_hosted(cfg.providers_file.as_deref()),
        None => provider.is_none(),
    }
}

fn door_answers(
    provider: Option<&dyn letibot_backend::MessagesBackend>,
    cfg: &crate::config::Config,
) -> bool {
    match provider {
        Some(p) => p.answers_now(),
        None => {
            letibot_provider::reach::answers_now(&format!("http://{}/", cfg.endpoint.authority()))
        }
    }
}

/// Whether a failure brought no answer at all, whatever its reason.
fn nothing_usable(e: &letibot_turn::HttpError) -> bool {
    match e {
        letibot_turn::HttpError::Io(_) | letibot_turn::HttpError::Malformed(_) => true,
        letibot_turn::HttpError::Status { code, .. } => *code >= 500,
    }
}

/// The door a summary turn runs against. Its round is not the turn loop's, so it waits its server
/// out here, by the same probe, the same backoff and the same budget a round does.
pub(crate) struct SummaryDoor<'a> {
    pub(crate) answerer: &'a letibot_turn::compaction::Answerer<'a>,
    pub(crate) hub: &'a std::sync::Arc<letibot_sessionlog::hub::Hub>,
    pub(crate) provider: Option<&'a dyn letibot_backend::MessagesBackend>,
    pub(crate) cfg: &'a crate::config::Config,
    /// What this summary has waited for a door of ours, across every cut of it. The restart window
    /// is the bound on the resends, and every cut advances it by at least its first wait.
    waited: std::cell::Cell<Duration>,
}

impl<'a> SummaryDoor<'a> {
    pub(crate) fn new(
        answerer: &'a letibot_turn::compaction::Answerer<'a>,
        hub: &'a std::sync::Arc<letibot_sessionlog::hub::Hub>,
        provider: Option<&'a dyn letibot_backend::MessagesBackend>,
        cfg: &'a crate::config::Config,
    ) -> SummaryDoor<'a> {
        SummaryDoor {
            answerer,
            hub,
            provider,
            cfg,
            waited: Default::default(),
        }
    }

    /// Wait for a server of ours that went away under the summary. `true` when it answers again and
    /// the summary goes out once more; `false` for any other failure, a window spent on the door, a
    /// stop or a closed session.
    ///
    /// The rule is the round's, from the restart arm of [`super::turns`]: a cut is sent again
    /// however often it comes, because a count of them says nothing about the record - the door in
    /// front of a pool restarts, drains and loses boxes - and what one costs is the conversation's
    /// whole record, not an answer. The restart window is the bound, and every cut advances it.
    pub(crate) fn came_back(&self, e: &letibot_turn::HttpError) -> bool {
        if !is_our_door(self.provider, self.cfg) || self.cfg.http_retries == 0 {
            return false;
        }
        // `spoke` is not a fact this door can see: the failure reaches it whole, not the stream it
        // came from. The flag only ADDS the mid-answer classes; a refused connect and a reset
        // before the first byte are the door being out, which the clause beside it covers.
        let ours_went_away = super::turns::restarting_door(e, true)
            || (nothing_usable(e) && !door_answers(self.provider, self.cfg));
        if !ours_went_away {
            return false;
        }
        let budget = self.cfg.self_door_restart_budget;
        let left = budget.saturating_sub(self.waited.get());
        if left.is_zero() {
            return false;
        }
        let host = self
            .provider
            .map_or_else(|| self.cfg.endpoint.authority(), |p| p.authority());
        self.hub.warn(
            "self_door_waiting",
            format!(
                "the model server at {host} went away under the summary; waiting for it to come \
                 back, for up to {}. esc esc stops the wait.",
                crate::restart::span(budget)
            ),
        );
        // A cut cost the door no work, so the next send waits the ladder's first step and whatever
        // the door asked for, exactly as a cut costs a round. The probe below decides when it goes
        // out: a box that is back is used at once, a box that is down is sent nothing.
        let asked = match e {
            letibot_turn::HttpError::Status {
                retry_after: Some(s),
                ..
            } => Duration::from_secs(*s),
            _ => Duration::ZERO,
        };
        let rung = letibot_http::retry::Policy::new(self.cfg.http_retries)
            .after(e, 0)
            .unwrap_or(letibot_http::retry::self_door_probe(0));
        let mut gap = rung.max(asked).min(left);
        let mut probe = 0;
        loop {
            if !self.wait_it_out(gap) {
                return false;
            }
            if door_answers(self.provider, self.cfg) {
                self.hub.warn(
                    "self_door_back",
                    format!(
                        "the model server at {host} answers again; the summary is asked again."
                    ),
                );
                return true;
            }
            let left = budget.saturating_sub(self.waited.get());
            if left.is_zero() {
                return false;
            }
            probe += 1;
            gap = letibot_http::retry::self_door_probe(probe).min(left);
        }
    }

    /// Sleep `gap` of the wait in 50 ms slices, so a stop key and a closing session are felt at
    /// once. `false` when one of them ended it; `true` when the time passed, which is window spent.
    fn wait_it_out(&self, gap: Duration) -> bool {
        let until = std::time::Instant::now() + gap;
        while std::time::Instant::now() < until {
            if self.hub.is_closed() || self.hub.has_queued_interrupt() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.waited.set(self.waited.get() + gap);
        true
    }
}

/// The status row while parked on a server that is out.
pub(crate) fn door_row(host: &str) -> String {
    format!("waiting for the model server at {host} - esc ends the turn, /models switches")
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
