//! The relay (R743 P8): one placement service per fleet. The hub - a box whose `hosts.toml` names
//! another machine - offers `placement` over the room's peer links; any other box forwards its
//! bridges' calls there, and decides on its own files while no hub answers.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_placement::wire::{Answer, Call};
use letibot_room::peer::Peer;

use super::service::Inner;

/// The peer verb the hub offers.
pub const VERB: &str = "placement";

/// `off` stops this box offering to its peers, whatever its `hosts.toml` says.
pub const HUB_ENV: &str = "LETIBOT_PLACEMENT_HUB";

/// How long a relayed call may take, beyond a wait's own timeout: a start probes hosts over ssh.
pub const RELAYED_WITHIN: Duration = Duration::from_secs(30);

/// The link to the other boxes, so a test hands in two fakes instead of a mesh.
pub trait Link: Send + Sync {
    /// This box's name on the mesh.
    fn me(&self) -> String;
    /// The linked boxes that offer `placement` now.
    fn hubs(&self) -> Vec<String>;
    fn call(&self, host: &str, body: &str, within: Duration) -> Result<String, String>;
}

pub struct PeerLink(pub Peer);

impl Link for PeerLink {
    fn me(&self) -> String {
        self.0.host().to_string()
    }
    fn hubs(&self) -> Vec<String> {
        self.0.offering(VERB)
    }
    fn call(&self, host: &str, body: &str, within: Duration) -> Result<String, String> {
        self.0.call(host, VERB, body, within)
    }
}

/// Whether this box is a hub: its `hosts.toml` names a machine other than itself, and the
/// operator did not turn it off.
pub(crate) fn offers(inner: &Inner) -> bool {
    if std::env::var(HUB_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("off")) {
        return false;
    }
    let local = inner.fleet.local();
    let (hosts, _) = inner.fleet.hosts();
    hosts
        .names()
        .iter()
        .any(|n| !n.eq_ignore_ascii_case(&local))
}

/// Routes a box's calls: to the hub while one is linked, else to this box's own service.
pub struct Relay {
    link: Box<dyn Link>,
    /// This box offers too: it decides for itself unless a smaller-named hub is linked.
    hub_here: bool,
    /// The last route said, so each change is said once and not once per call.
    said: Mutex<String>,
}

impl Relay {
    pub fn new(link: Box<dyn Link>, hub_here: bool) -> Relay {
        Relay {
            link,
            hub_here,
            said: Mutex::new(String::new()),
        }
    }

    /// The hub this box's calls go to, `None` for this box. Two hubs: the smaller name wins.
    pub fn hub(&self) -> Option<String> {
        let mut hubs = self.link.hubs();
        let me = self.link.me();
        if self.hub_here {
            hubs.push(me.clone());
        }
        hubs.sort();
        hubs.dedup();
        if hubs.len() > 1 {
            self.say(format!(
                "placement: {} all offer placement; {} decides for the fleet",
                hubs.join(", "),
                hubs[0]
            ));
        }
        hubs.into_iter().next().filter(|h| *h != me)
    }

    fn say(&self, line: String) {
        let mut said = self.said.lock().unwrap_or_else(|e| e.into_inner());
        if *said != line {
            eprintln!("harnessd: {line}");
            *said = line;
        }
    }

    /// One call: relayed to the hub, or answered here when no hub is linked or it did not answer.
    pub(crate) fn route(&self, c: Call, inner: &Inner) -> Answer {
        let Some(hub) = self.hub() else {
            if !self.hub_here {
                self.say("placement: no hub linked, deciding on this box".into());
            }
            return inner.handle(c);
        };
        let within = match &c {
            Call::Wait { timeout_ms, .. } => {
                Duration::from_millis(*timeout_ms).min(Duration::from_secs(120)) + RELAYED_WITHIN
            }
            _ => RELAYED_WITHIN,
        };
        let body = match serde_json::to_string(&c) {
            Ok(b) => b,
            Err(e) => return Answer::refused(format!("not a placement call: {e}")),
        };
        match self
            .link
            .call(&hub, &body, within)
            .and_then(|back| serde_json::from_str::<Answer>(&back).map_err(|e| e.to_string()))
        {
            Ok(a) => {
                self.say(format!("placement: relayed to hub {hub}"));
                a
            }
            Err(why) => {
                self.say(format!(
                    "placement: hub {hub} away ({why}), deciding on this box"
                ));
                inner.handle(c)
            }
        }
    }
}

/// The hub's side: a peer's call answered by this box's own service.
pub(crate) fn answer(inner: &Inner, body: &str) -> String {
    let a = match serde_json::from_str::<Call>(body) {
        Ok(c) => inner.handle(c),
        Err(e) => Answer::refused(format!("not a placement call: {e}")),
    };
    serde_json::to_string(&a).unwrap_or_else(|_| "{}".into())
}

/// Wire a running service to the mesh: offer when this box is a hub, relay otherwise.
pub(crate) fn attach(inner: &Arc<Inner>, peer: Peer) -> Arc<Relay> {
    let hub_here = offers(inner);
    if hub_here {
        let served = Arc::clone(inner);
        peer.offer(
            vec![VERB.to_string()],
            Arc::new(move |_far: &str, _verb: &str, body: &str| answer(&served, body)),
        );
        eprintln!("harnessd: placement offered to this box's peers");
    }
    Arc::new(Relay::new(Box::new(PeerLink(peer)), hub_here))
}

#[cfg(test)]
mod tests;
