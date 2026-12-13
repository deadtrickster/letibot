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

/// The state words that mean a child is still there. The empty word is the belt for a row whose
/// state was never said: `note_the_live_model` says the child's model and nothing else, and a fold
/// that replaces the row rather than merging leaves `""` where the state was.
const STILL_THERE: &[&str] = &["", "queued", "running", "opening", "held"];

/// Whether the count above keeps a child with this state word on the wall. A door rather than the
/// list, so that a test asking whether a row is still counted running answers from the rule the
/// count itself uses, and cannot drift from it.
pub fn still_there(state: &str) -> bool {
    STILL_THERE.contains(&state)
}

pub struct DaemonFacts {
    hub: Arc<Hub>,
    disclosures: DisclosureSlot,
    model_door: ModelDoorSlot,
    /// The doors this box answers on, rendered at the call (R511): a closure and not a String, so a
    /// door the operator appended to providers.toml under a running daemon is here, and so the
    /// `harness` tool costs one file read rather than a prompt that goes stale.
    doors: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// What a child of this session runs on when nobody names a model (R511).
    child_default: Option<String>,
}

impl DaemonFacts {
    pub fn new(hub: Arc<Hub>, disclosures: DisclosureSlot, model_door: ModelDoorSlot) -> Self {
        DaemonFacts {
            hub,
            disclosures,
            model_door,
            doors: None,
            child_default: None,
        }
    }

    /// The doors section: what this box can answer on, and where a child goes by default.
    pub fn with_doors(
        mut self,
        doors: Arc<dyn Fn() -> String + Send + Sync>,
        child_default: Option<String>,
    ) -> Self {
        self.doors = Some(doors);
        self.child_default = child_default;
        self
    }
}

impl HarnessFacts for DaemonFacts {
    /// R511: "use X subagents" is answered with the doors this box can answer on, each with the
    /// model a bare word for it sends, and what a child runs on when nobody names one. A model
    /// cannot derive any of it, and three spawns on the Mac went on guessing at it.
    fn doors(&self) -> Option<(String, Option<String>)> {
        let doors = self.doors.as_ref()?();
        Some((doors, self.child_default.clone()))
    }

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
            .filter(|s| still_there(&s.state))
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
