//! `workflow.toml`: a workflow's name, what it is for, and what it may ask for. It bounds the
//! requests of a module nobody can read; it does not confine a program that is granted.

use letibot_workflow::{SessionSpec, Step};
use serde::Deserialize;

/// The manifest's file name, beside the module.
pub const FILE: &str = "workflow.toml";

/// A workflow's name is part of a run's id, a directory and a board row.
const NAME_MAX: usize = 40;

/// An unknown key refuses the file: a grant for something this host does not know would otherwise
/// read as a grant for nothing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub grant: Grant,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// The programs a command step may name, matched against `argv[0]` as written.
    #[serde(default)]
    pub exec: Vec<String>,
    /// The models a session step may name. Present (even empty) is what allows a session at all:
    /// `[]` allows one on the box's own default model and refuses one that names a model.
    /// Absent allows no session, the same way an absent `exec` runs no command.
    #[serde(default)]
    pub session: Option<Vec<String>>,
    /// The file a run's progress is written to, in the run's own folder. It is the guest's data,
    /// not its door: the host writes it, and the name is checked to be one file name.
    #[serde(default)]
    pub progress: Option<String>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let m: Manifest = toml::from_str(text).map_err(|e| format!("{FILE}: {e}"))?;
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if m.name.is_empty() || m.name.len() > NAME_MAX || !m.name.chars().all(plain) {
            return Err(format!(
                "{FILE}: `name` is 1 to {NAME_MAX} of a-z, 0-9 and `-`, not {:?}",
                m.name
            ));
        }
        if let Some(name) = &m.grant.progress {
            // One file name in the run's own folder: a path would be a write outside it, and the
            // grant bounds what a workflow may ask for, not where the host keeps its files.
            let one_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
            if name.is_empty() || !name.chars().all(one_name) || name.contains("..") {
                return Err(format!(
                    "{FILE}: `progress` is one file name written in the run's own folder, not {name:?}"
                ));
            }
        }
        Ok(m)
    }
}

impl Grant {
    /// Why this step may not run, or `None` when it may.
    pub fn refusal(&self, step: &Step) -> Option<String> {
        match step {
            Step::Command(c) => self.command_refusal(c),
            Step::Session(s) => self.session_refusal(s),
        }
    }

    fn command_refusal(&self, c: &letibot_workflow::CommandSpec) -> Option<String> {
        let Some(program) = c.argv.first() else {
            return Some("the command names no program".into());
        };
        if c.deadline_s == 0 {
            return Some("the command has no time to run: `deadline_s` is 0".into());
        }
        (!self.exec.contains(program))
            .then(|| format!("`{program}` is not in `[grant] exec` of {FILE}"))
    }

    fn session_refusal(&self, s: &SessionSpec) -> Option<String> {
        if self.session.is_none() {
            return Some(format!(
                "no session may run: `[grant] session` is not in {FILE}"
            ));
        }
        if s.prompt.trim().is_empty() {
            return Some("the session has no brief: `prompt` is empty".into());
        }
        if s.deadline_s == 0 {
            return Some("the session has no time to run: `deadline_s` is 0".into());
        }
        match (&s.model, self.session.as_deref().unwrap_or_default()) {
            (Some(m), allowed) if !allowed.contains(m) => Some(format!(
                "`{m}` is not in `[grant] session` of {FILE}, which names {}",
                if allowed.is_empty() {
                    "no model: only the box's default".to_string()
                } else {
                    allowed.join(", ")
                }
            )),
            _ => None,
        }
    }
}
