//! What the room asks when a prompt into another project's session stands on a schedule's name:
//! is THIS process that row's run, and does the row as written name that session?

use std::path::PathBuf;

use super::Live;
use super::config::Action;

/// The door. It is the schedule's own words - the row in `projects.toml` - read now, and the runs
/// the engine has going.
pub struct ScheduleConsent {
    live: Live,
    registry: PathBuf,
}

impl ScheduleConsent {
    pub fn new(live: Live, registry: PathBuf) -> ScheduleConsent {
        ScheduleConsent { live, registry }
    }
}

impl letibot_room::Schedules for ScheduleConsent {
    /// The process must be a run of exactly this row, and the row as written today must name
    /// exactly this session. Anything else is a prompt that is not this row's, and the operator's
    /// message remains the way to send one.
    fn consents(&self, pid: Option<u32>, schedule: &str, session: &str) -> Result<(), String> {
        let Some(pid) = pid else {
            return Err(
                "the room named no process for this connection, so nothing can say it is a run"
                    .to_string(),
            );
        };
        match self.live.schedule_of(pid) {
            None => {
                return Err(format!(
                    "no run of `{schedule}` is going under pid {pid}; a schedule's name consents \
                     only while its own run is the one asking"
                ));
            }
            Some(id) if id != schedule => {
                return Err(format!(
                    "pid {pid} is a run of `{id}`, not of `{schedule}`: a row consents for its own \
                     run and for no other"
                ));
            }
            Some(_) => {}
        }
        // Read again rather than remembered: an operator who took the row away has withdrawn the
        // word, and a run still going does not keep a consent that no longer exists.
        let loaded = super::config::load(&self.registry);
        let Some(row) = loaded.schedules.iter().find(|s| s.id == schedule) else {
            return Err(format!(
                "no schedule `{schedule}` is written in {}",
                self.registry.display()
            ));
        };
        match &row.action {
            Action::Prompt {
                session: Some(target),
                ..
            } if target == session => Ok(()),
            Action::Prompt {
                session: Some(target),
                ..
            } => Err(format!(
                "`{schedule}` names the session `{target}`, not `{session}`: write the session's \
                 id (`{session}`) in the row to let this run prompt it"
            )),
            Action::Prompt { session: None, .. } => Err(format!(
                "`{schedule}` starts a session of its own, it does not prompt one: a prompt into \
                 `{session}` needs `session = \"{session}\"` in the row"
            )),
            Action::Command { .. } => Err(format!(
                "`{schedule}` runs a command and prompts no session, so it consents to no prompt"
            )),
        }
    }
}
