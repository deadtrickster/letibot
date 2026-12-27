//! `workflow.toml`: a workflow's name, what it is for, and what it may ask for. It bounds the
//! requests of a module nobody can read; it does not confine a program that is granted.

use letibot_workflow::Step;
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
        Ok(m)
    }
}

impl Grant {
    /// Why this step may not run, or `None` when it may.
    pub fn refusal(&self, step: &Step) -> Option<String> {
        let Step::Command(c) = step;
        let Some(program) = c.argv.first() else {
            return Some("the command names no program".into());
        };
        if c.deadline_s == 0 {
            return Some("the command has no time to run: `deadline_s` is 0".into());
        }
        (!self.exec.contains(program))
            .then(|| format!("`{program}` is not in `[grant] exec` of {FILE}"))
    }
}
