//! The build the daemon this head is attached to runs, against this head's own: a deploy replaces
//! the harnessd under a daemon that has not re-executed onto it yet, and the head says so and names
//! the restart rather than answering from an old build in silence.

use std::path::Path;
use std::sync::OnceLock;

/// The record this binary carries, findable in its bytes without running it. Bracketed and closed
/// by `];` so the marker's own literal below is not read as a record.
pub const RECORD: &str = concat!("LETIBOT_BUILD_STAMP=[", env!("LETIBOT_BUILD_STAMP"), "];");

/// This head's build: the one the install put beside the harnessd a start runs, so the daemon and
/// the head of one install carry it alike.
pub fn mine() -> &'static str {
    static MINE: OnceLock<String> = OnceLock::new();
    MINE.get_or_init(|| {
        letibot_sessionlog::build_stamp::stamp_in(RECORD.as_bytes())
            .unwrap_or_else(|| env!("LETIBOT_BUILD_STAMP").to_string())
    })
}

/// The build the daemon beside `socket` says it runs. `None` when it wrote no record naming one: a
/// daemon that predates the field is an unknown, never a mismatch.
pub fn running(socket: &Path) -> Option<String> {
    letibot_sessionlog::placement::build(socket)
}

/// What the head says when the daemon is another build than this one: both builds, and the verb
/// that moves the daemon onto the installed one.
pub fn sentence(running: &str, mine: &str) -> String {
    format!(
        "this daemon runs build {running} and this head is build {mine}: the daemon has not \
         re-executed onto the build installed over it yet, so answers here come from {running}. \
         `/restart` replaces it on the installed build, keeping its host jobs."
    )
}
