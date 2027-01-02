//! Where a session with no head runs its tools. `[seat] default` says `vm` or `host`; a VM is the
//! default because the VM is the boundary, so `allow-all` refuses nothing inside it; a person's own
//! top-level session stays on the host, and a box that cannot start a VM warns and takes the host.

use std::path::PathBuf;

use letibot_tools::builtins::task::Placement;

pub use leticode_config::SeatDefault;

/// The warning code a fallback is filed under: the placement the file asked for could not be
/// given, and the session runs on the host instead. One code, so a head styles one kind of line.
pub const FELL_BACK: &str = "seat_host";

/// Who is in front of the session. The one distinction a placement turns on: a seat nobody watches
/// gets the VM, and a person at a head gets the host they are sitting at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seat {
    /// A person at this box's head, or the session their daemon opened for them.
    Interactive,
    /// A package, a subagent, a queue gate: nobody is attached to answer a card.
    Headless,
}

/// Whether this machine can start a firecode VM. A trait so a test can answer it without a
/// firecode: the decision is the thing under test, and a boot is minutes.
pub trait Ready: Send + Sync {
    fn ready(&self) -> Result<PathBuf, String>;
}

/// The real answer, and the same criterion `[queue] gate_in = "firecode"` uses
/// ([`crate::mergequeue::gate_firecode::Doctor`]): the CLI is installed, `/dev/kvm` is there on
/// Linux, and `firecode doctor` passes. Asked once per process, so a start pays no doctor twice.
pub struct Doctor;

impl Ready for Doctor {
    fn ready(&self) -> Result<PathBuf, String> {
        use crate::mergequeue::gate_firecode::Ready as _;
        static ASKED: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        ASKED
            .get_or_init(|| crate::mergequeue::gate_firecode::Doctor.ready())
            .clone()
    }
}

/// What a start was told to do, and what a fallback owes the reader when it could not be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decided {
    pub placement: Placement,
    /// The one warning a fallback is worth: a code ([`FELL_BACK`]) and the sentence naming why.
    /// `None` when the ask was met, and when nobody was asked for anything.
    pub warning: Option<(String, String)>,
}

/// The placement for one seat. `asked` is what somebody SAID - a `vm: true`/`vm: false`, a `--vm`,
/// a `--host`, a `where`. A placement asked for is returned as asked and never judged again:
/// the refusal for a VM this box cannot start is the open's, by name, and swallowing it would lie.
pub fn decide(
    asked: Option<Placement>,
    seat: Seat,
    default: SeatDefault,
    ready: &dyn Ready,
) -> Decided {
    let met = |p: Placement| Decided {
        placement: p,
        warning: None,
    };
    if let Some(asked) = asked {
        return met(asked);
    }
    if seat == Seat::Interactive || default == SeatDefault::Host {
        return met(Placement::Host);
    }
    match ready.ready() {
        Ok(_) => met(Placement::Firecode),
        // Not a refusal: the session runs here, and the one line says which fact of this machine
        // made it so. `firecode doctor`'s own words, because they are what a person would act on.
        Err(why) => Decided {
            placement: Placement::Host,
            warning: Some((
                FELL_BACK.to_string(),
                format!(
                    "[seat] default = \"vm\" asks for a firecode VM, and this machine cannot \
                     start one: {why}. The session's tools run on this box instead"
                ),
            )),
        },
    }
}

/// `[seat] default` for a workspace: the project file's word, else the user file's, else
/// [`SeatDefault::Vm`]. The second half is a sentence for a `leticode.toml` that would not parse,
/// which is not a refusal: a session that would not start over a preference is worse off misplaced.
pub fn default_for(
    workspace: &std::path::Path,
    read_project: bool,
) -> (SeatDefault, Option<String>) {
    let loaded = leticode_config::load_user_keeping_last_good();
    let mut warning = (!loaded.warnings.is_empty()).then(|| loaded.warnings.join(" · "));
    let (default, project_warning) =
        leticode_config::seat_default(&loaded.config, workspace, read_project);
    if let Some(w) = project_warning {
        warning = Some(match warning {
            Some(had) => format!("{had} · {w}"),
            None => w,
        });
    }
    (default, warning)
}

#[cfg(test)]
mod tests;
