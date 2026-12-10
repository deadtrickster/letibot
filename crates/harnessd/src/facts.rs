//! The daemon's answer to [`letibot_tools::builtins::harness_view::HarnessFacts`] what a
//! session may know about itself. The trait lives in `letibot-tools` so that crate keeps
//! depending on nothing above it

use std::sync::Arc;

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::view::TurnState;
use letibot_tools::builtins::harness_view::HarnessFacts;

/// The disclosures, filled once the session is wired. A slot, not a value: the tool is
/// registered before the gate, the backend and the role it describes exist. Filled once, so
/// the mode line can be stale.
pub type DisclosureSlot = Arc<std::sync::Mutex<Vec<(String, String, String)>>>;

/// The model this session's turns ACTUALLY go to now - the live door after every `/models`
/// switch, in the spelling `Harness::provider_line` gives - seeded at open and rewritten by
/// every door that moves the model. The slot above holds what the CONFIGURATION said at open,
/// which no switch moves, so the `[session model]` disclosure headlines this and follows it
/// with the configured line.
pub type ModelDoorSlot = Arc<std::sync::Mutex<Option<String>>>;

/// The state words that mean a child is still there. The empty word is a model-only update -
/// `note_the_live_model` says the child's model and nothing else - so such a row stays in the
/// list carrying the new model rather than reading as finished.
const STILL_THERE: &[&str] = &["", "queued", "running", "opening", "held"];

pub struct DaemonFacts {
    hub: Arc<Hub>,
    disclosures: DisclosureSlot,
    model_door: ModelDoorSlot,
}

impl DaemonFacts {
    pub fn new(hub: Arc<Hub>, disclosures: DisclosureSlot, model_door: ModelDoorSlot) -> Self {
        DaemonFacts {
            hub,
            disclosures,
            model_door,
        }
    }
}

impl HarnessFacts for DaemonFacts {
    fn disclosures(&self) -> Vec<(String, String, String)> {
        let slot = self
            .disclosures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let door = self
            .model_door
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut out = Vec::with_capacity(slot.len() + 1);
        for (subject, state, detail) in slot {
            if subject == "session model" {
                // R481: the headline is the door the turns go to NOW; the configured
                // precedence follows as a secondary line, never the other way round.
                out.push(match &door {
                    Some(door) => (
                        subject,
                        state,
                        format!(
                            "main {door} — the model this session's turns go to now.\n\
                             A `/models` switch moves this line and nothing else.\n\
                             configured: {}",
                            detail.strip_prefix("main ").unwrap_or(&detail)
                        ),
                    ),
                    None => (subject, state, detail),
                });
                continue;
            }
            out.push((subject, state, detail));
        }
        // The children, read live off the hub: its `Subagent` fold is what keeps each child's
        // model current (every switch arm says the child's new model on the parent's hub), so
        // this list cannot go stale the way a filled-once slot would.
        let live: Vec<_> = self
            .hub
            .snapshot()
            .subagents
            .into_iter()
            .filter(|s| STILL_THERE.contains(&s.state.as_str()))
            .collect();
        if !live.is_empty() {
            let mut detail =
                String::from("this session's children, each with the model it runs on now:\n");
            for s in &live {
                let who = if s.slug.is_empty() {
                    s.session_id.as_str()
                } else {
                    &s.slug
                };
                let model = if s.model.is_empty() {
                    "unnamed"
                } else {
                    &s.model
                };
                detail.push_str(&format!("  {who} ({}) — {model}\n", s.session_id));
            }
            out.push((
                "subagents".into(),
                format!("{} running", live.len()),
                detail.trim_end().to_string(),
            ));
        }
        out
    }

    fn warnings(&self) -> Vec<(String, String, u64)> {
        let now = letibot_sessionlog::event::now_ms();
        self.hub
            .snapshot()
            .warnings
            .into_iter()
            .map(|w| {
                (
                    w.code,
                    w.detail,
                    // Age rather than a timestamp: a session's clock is hours
                    // old by the time it reads this, and "four seconds ago" is
                    // the fact a model is asking for.
                    now.saturating_sub(w.ts) / 1000,
                )
            })
            .collect()
    }

    fn turn(&self) -> Option<(bool, usize, String)> {
        let snap = self.hub.snapshot();
        let t = snap.turn?;
        Some((
            matches!(t.state, TurnState::Running),
            t.calls.len(),
            t.model,
        ))
    }

    fn heads(&self) -> Vec<(String, String)> {
        self.hub
            .snapshot()
            .heads
            .into_iter()
            .map(|h| (h.kind, h.identity))
            .collect()
    }

    fn screen(&self) -> Option<(usize, usize, Vec<String>)> {
        // Ask nobody when nobody is there. Without this the tool would sit out
        // the whole deadline on every one-shot run, and a model that waited two
        // seconds for silence reads it as a slow screen rather than no screen.
        if self.hub.snapshot().heads.is_empty() {
            return None;
        }
        let (req_id, rx) = self.hub.request_screen();
        match rx.recv_timeout(SCREEN_DEADLINE) {
            Ok(screen) => Some(screen),
            Err(_) => {
                // Forget it under the lock before returning, so a head that
                // draws late finds nothing waiting instead of parking a row
                // nobody will ever read.
                self.hub.abandon_screen(&req_id);
                None
            }
        }
    }
}

/// How long a head gets to draw itself and answer. A head redraws on the event that carries
/// the request, so the honest cost is one round trip and one frame; the two seconds are for
/// a wedged head.
const SCREEN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
