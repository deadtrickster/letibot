//! A build that names no `memory` is refused at the door, on a box whose memory cap can be set: the
//! fixture's own process host lists no job afterwards, which is what "no process was spawned" means
//! here. A box with no `/proc/meminfo` (a Mac) runs every command uncapped, so there is nothing to
//! refuse and this test measures nothing there.

use letibot_tools::ProcessHost;
use letibot_tools::testing::runner_harness;
use letibot_transcript::ToolOutcome;
use serde_json::json;

/// What this file needs: a cgroup this user may write (the fixture's process host) and a machine
/// whose memory can be read (the cap that is then set).
const APPARATUS: &str =
    "a cgroup v2 subtree this user may write, and a machine whose memory can be read";

/// The cap is in force, the command is a build, and nothing starts: `NotRun`, the sentence, and an
/// empty job list. The three controls in the same test are what make it a rule rather than a blanket
/// refusal - the same build with `memory` named runs, a version check runs under the default, and a
/// command that is not a build runs.
#[test]
fn a_build_under_the_built_in_cap_is_refused_and_nothing_is_spawned() {
    let Some(_) = letibot_tokencore::apparatus::applies(APPARATUS, cfg!(target_os = "linux"))
    else {
        return;
    };
    let mut h = match runner_harness() {
        Ok(h) => h,
        Err(e) => {
            return letibot_tokencore::apparatus::absent(&format!("a process host: {e}"));
        }
    };
    let host = h.processes.clone().expect("the fixture's host");

    let refused = h.call("bash", &json!({"command": "make -j8"}).to_string());
    let ToolOutcome::NotRun { why } = &refused.outcome else {
        panic!(
            "a build under the built-in cap was not refused: {:?}\n{}",
            refused.outcome,
            refused.render()
        );
    };
    assert!(
        why.contains("`make`") && why.contains("64 MiB"),
        "the refusal does not name the program and the cap: {why}"
    );
    assert!(
        refused.payload.contains("`memory`") && refused.payload.contains("[memory] default"),
        "the refusal does not carry the two ways out: {}",
        refused.payload
    );
    assert!(
        host.jobs().is_empty(),
        "a process was spawned for a call that was refused: {:?}",
        host.jobs()
    );

    // The same build with its memory named is not the same call: it runs.
    let ran = h.call(
        "bash",
        &json!({"command": "make -j8", "memory": "2G"}).to_string(),
    );
    assert!(
        !matches!(ran.outcome, ToolOutcome::NotRun { .. }),
        "a build that named its memory was still refused: {}",
        ran.render()
    );
    assert!(
        !host.jobs().is_empty(),
        "the control ran nothing, so the empty list above proves nothing"
    );

    // And the cheapest call a model makes is not a build: a version check runs under the default.
    let version = h.call("bash", &json!({"command": "make --version"}).to_string());
    assert!(
        !matches!(version.outcome, ToolOutcome::NotRun { .. }),
        "a version check was refused as a build: {}",
        version.render()
    );

    // The class is one class: an ordinary command under the default is untouched.
    let plain = h.call("bash", &json!({"command": "true"}).to_string());
    assert!(
        !matches!(plain.outcome, ToolOutcome::NotRun { .. }),
        "a command that is not a build was refused for its cap: {}",
        plain.render()
    );
}
