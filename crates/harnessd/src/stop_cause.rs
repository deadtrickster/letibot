//! WHO stopped a session: the two spellings of one fact, converted in one place. The hub carries
//! `StopCause` and the runner speaks `StopBy`; neither crate can depend on the other, so this seam
//! is the only one. Both directions are exhaustive `match`es, so a new cause cannot slip past here.

use letibot_sessionlog::stop::StopCause;
use letibot_tools::builtins::task::StopBy;

/// The runner's cause, for a fact the hub carried. Public because a daemon's own fixtures and
/// callers outside this crate (an integration test draining `Work::Close`) hold the hub's spelling
/// and need the runner's.
pub fn into_stop_by(cause: StopCause) -> StopBy {
    match cause {
        StopCause::Person => StopBy::Person,
        StopCause::Parent => StopBy::Parent,
        StopCause::Ancestor(actor) => StopBy::Ancestor(actor),
        StopCause::DaemonClose => StopBy::DaemonClose,
        StopCause::DaemonStop => StopBy::DaemonStop,
        StopCause::DaemonVmReap => StopBy::DaemonVmReap,
        StopCause::JobsKilled => StopBy::JobsKilled,
        StopCause::Unsaid => StopBy::Unsaid,
    }
}

/// The hub's spelling of a cause the runner has, for an act that has to travel to a session: a
/// child's stop is submitted as an interrupt, and the child stops its own children on it.
pub fn from_stop_by(by: StopBy) -> StopCause {
    match by {
        StopBy::Person => StopCause::Person,
        StopBy::Parent => StopCause::Parent,
        StopBy::Ancestor(actor) => StopCause::Ancestor(actor),
        StopBy::DaemonClose => StopCause::DaemonClose,
        StopBy::DaemonStop => StopCause::DaemonStop,
        StopBy::DaemonVmReap => StopCause::DaemonVmReap,
        StopBy::JobsKilled => StopCause::JobsKilled,
        StopBy::Unsaid => StopCause::Unsaid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every cause there is, both ways: the hub's spelling and the runner's say the same thing, and
    /// an ancestor keeps the session that acted. The list is the whole of each enum - a new variant
    /// is a compile error in the two conversions above before it is a test failure here.
    #[test]
    fn the_two_spellings_of_a_cause_say_one_thing() {
        let all = vec![
            StopCause::Person,
            StopCause::Parent,
            StopCause::Ancestor("s-1793291906601242000".to_string()),
            StopCause::Ancestor(String::new()),
            StopCause::DaemonClose,
            StopCause::DaemonStop,
            StopCause::DaemonVmReap,
            StopCause::JobsKilled,
            StopCause::Unsaid,
        ];
        for cause in all {
            let by = into_stop_by(cause.clone());
            assert_eq!(from_stop_by(by.clone()), cause, "{cause:?} round-trips");
            // And the ROW keeps the runner's spelling, which is what a later daemon reads back.
            assert_eq!(
                StopBy::from_word(Some(&by.as_word())),
                by,
                "{cause:?} survives the row"
            );
        }
    }
}
