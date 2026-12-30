//! Waiting for a fake Claude Code's `stdin` to carry what the assertion will assert.
//!
//! The fake logs each line of its stdin the moment it reads it, and the bridge writes the
//! `initialize` control frame into the pipe before the user message. So the log file EXISTS from the
//! first frame onward, and a test that waits for the file - as this one did - asserts its content a
//! beat too early on a box that schedules the second write after the first read. The fact under
//! test is the marker, not the inode.

use std::path::Path;
use std::time::{Duration, Instant};

/// The fake's `stdin`, once it carries `marker`. `patience` is a WEDGE bound, put past anything the
/// app waits out on its own (`daemon::START_PATIENCE`, the model and mode patiences): a box that
/// takes longer than this has lost the child, it has not scheduled it late. The failure says which,
/// with everything the file did hold.
pub fn wait_for_stdin(bin: &Path, marker: &str, patience: Duration) -> String {
    let file = bin.join("stdin");
    let began = Instant::now();
    loop {
        let got = std::fs::read_to_string(&file).unwrap_or_default();
        if got.contains(marker) {
            return got;
        }
        assert!(
            began.elapsed() < patience,
            "`{}` never carried {marker:?} in {:?}; it held {:?}",
            file.display(),
            began.elapsed(),
            got
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
