//! Waiting for a fake Claude Code's `stdin` to carry what the assertion will assert.
//! The fake logs each line as it reads it, and the bridge writes `initialize` before the user
//! message: the log exists from the first frame, so wait for the marker, not the inode.

use std::path::Path;
use std::time::{Duration, Instant};

/// The fake's `stdin`, once it carries `marker`. `patience` is a WEDGE bound, past anything the
/// app waits out on its own (`daemon::START_PATIENCE`, the model and mode patiences): a box slower
/// than this has lost the child, not scheduled it late. The failure names what the file held.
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
