//! `/remote-control`: expose this session to the head API (LibreChat), or take it down.
//!
//! The flag is the session's own row (`session.remote_control`, v74), off by default and never
//! copied to a child: a child's row is its own. The head sees the state as a settings row, which
//! is what draws the mark on its status line; the head API reads the row from the store.

use letibot_sessionlog::protocol::{REMOTE_CONTROL_KEY, SettingRow};

use crate::nag_pause::NagBy;
use crate::slash::{RemoteControlVerb, SlashReply};

use super::Harness;

impl Harness {
    /// Whether this session is exposed to the head API right now, read from its row. With no store
    /// nothing was ever written, so the answer is off.
    pub(crate) fn remote_control(&self) -> bool {
        self.store
            .as_ref()
            .and_then(|s| s.remote_control(&self.cfg.session_id).ok())
            .unwrap_or(false)
    }

    /// The settings row a head draws the status mark from.
    pub(crate) fn remote_control_row(&self) -> SettingRow {
        SettingRow {
            key: REMOTE_CONTROL_KEY.into(),
            value: if self.remote_control() { "on" } else { "off" }.into(),
            source: "this session's row".into(),
            editable: "`/remote-control on|off` exposes or hides this conversation for the head \
                       API (LibreChat)"
                .into(),
            choices: vec!["on".into(), "off".into()],
            tools: Vec::new(),
        }
    }

    /// `/remote-control [on|off|status]`. Only the operator's line reaches it, as `/subagents` does:
    /// exposure is a capability the operator grants, not one a model grants itself.
    pub(crate) fn remote_control_verb(&mut self, want: RemoteControlVerb, by: NagBy) -> SlashReply {
        if by != NagBy::Operator {
            return SlashReply {
                lines: vec![format!(
                    "`/remote-control` is the operator's verb: {} cannot expose this session to \
                     the head API. Ask the operator, or run `/remote-control status` from a head \
                     to see the state in force.",
                    by.words()
                )],
                ok: false,
            };
        }
        let Some(store) = &self.store else {
            return SlashReply {
                lines: vec![
                    "no store: this daemon writes no session row, so `/remote-control` has nowhere \
                     to persist the exposure and it stays off."
                        .into(),
                ],
                ok: false,
            };
        };
        let current = store.remote_control(&self.cfg.session_id).unwrap_or(false);
        let next = match want {
            RemoteControlVerb::Status => {
                return SlashReply {
                    lines: vec![format!(
                        "remote-control: {} — {}",
                        if current { "on" } else { "off" },
                        if current {
                            "the head API lists this session and can drive it"
                        } else {
                            "this session is not exposed to the head API; `/remote-control on` \
                             exposes it"
                        }
                    )],
                    ok: true,
                };
            }
            RemoteControlVerb::On => true,
            RemoteControlVerb::Off => false,
            RemoteControlVerb::Toggle => !current,
        };
        if let Err(e) = store.set_remote_control(&self.cfg.session_id, next) {
            return SlashReply {
                lines: vec![format!(
                    "remote-control was not changed: the session row could not be written ({e}); \
                     it is still {}",
                    if current { "on" } else { "off" }
                )],
                ok: false,
            };
        }
        // Quietly: this verb also answers while a turn is running, and a republish that polls a
        // door would spend a provider request inside the turn for a row the head only draws.
        self.publish_settings_quietly();
        SlashReply {
            lines: vec![format!(
                "remote-control: {} — {}",
                if next { "on" } else { "off" },
                if next {
                    "exposed to the head API (LibreChat); `/remote-control off` hides it again"
                } else {
                    "hidden from the head API; `/remote-control on` exposes it again"
                }
            )],
            ok: true,
        }
    }
}
