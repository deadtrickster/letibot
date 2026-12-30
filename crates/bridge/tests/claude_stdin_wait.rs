//! The wait that replaced `while !bin.join("stdin").exists()`, tested on the interleaving a loaded
//! box produced: the file is there, it holds the `initialize` control frame, and the brief arrives
//! afterwards. A wait that stops at the inode returns the frame, and the assertion on the brief then
//! fails a start that queued everything correctly - which is what `claude_start.rs:87` did at load 44.

#[path = "support/stdin_wait.rs"]
mod stdin_wait;

use std::io::Write;
use std::time::Duration;

#[test]
fn a_stdin_holding_only_the_initialize_frame_is_not_the_brief_arriving() {
    let dir = std::env::temp_dir().join(format!(
        "letibot-stdin-wait-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("the fake's directory");
    // Where the fake is at the moment the old wait used to stop: one line logged, and it is the
    // frame the bridge sends before the user message.
    std::fs::write(
        dir.join("stdin"),
        "{\"type\":\"control_request\",\"request_id\":\"letibot-init\",\"request\":\
         {\"subtype\":\"initialize\",\"hooks\":{}}}\n",
    )
    .expect("the frame is logged first");

    let late = dir.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(late.join("stdin"))
            .expect("the fake keeps its log open");
        f.write_all(b"{\"type\":\"user\",\"message\":\"BRIEF-MARKER: say one line\"}\n")
            .expect("the brief reaches the log");
    });

    let got = stdin_wait::wait_for_stdin(&dir, "BRIEF-MARKER", Duration::from_secs(20));
    writer.join().expect("the writer finished");
    assert!(
        got.contains("BRIEF-MARKER"),
        "the wait returned before the brief reached the log: {got}"
    );
    // The frame it waited past is still in there: the fake appends its lines, it does not replace.
    assert!(got.contains("control_request"), "{got}");
    let _ = std::fs::remove_dir_all(&dir);
}
