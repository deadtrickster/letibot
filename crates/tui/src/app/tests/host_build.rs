//! The head's stack is built on its own thread: the first frame draws one line saying the list is
//! being built, and the layer's drawing appears later. A real build is asked for, so a thread that
//! never starts would fail here.

use super::*;
use crate::app::sessions_pane::{Host, HostBuild, RanoLoader};
use letibot_plugins::Stack;
use std::sync::Arc;
use std::time::Duration;

/// A head with one session of the operator's, and nothing on its stack yet. This file's head is
/// the one that does NOT build where it stands: the thread is what these two tests are about.
pub(super) fn a_head_with_a_session() -> App {
    let mut a = app();
    a.host_inline.set(false);
    a.apply(hello(
        "s-head",
        vec![brief("s-head", "the head's own conversation", false)],
        Hub::new("s-head").snapshot(),
    ));
    a
}

/// The frame that asks for a stack does not wait, and draws one line about the build, not a list of
/// its own. The test holds the build open and hands over the real `Host`, so no session row shows
/// before the layer's answer.
#[test]
fn the_head_draws_one_line_before_the_host_is_built() {
    let mut a = a_head_with_a_session();
    let workspace = a.workspace_path();
    let (tx, rx) = std::sync::mpsc::channel();
    *a.host_build.get_mut() = Some(HostBuild {
        workspace: workspace.clone(),
        settled: rx,
        rest: None,
        asked_at: std::time::Instant::now(),
    });

    let first = a.picker_lines(100).join("\n");
    assert!(
        first.contains(letibot_plugin::sessions::LOADING),
        "the first frame says the list is being built:\n{first}"
    );
    assert!(
        !first.contains("the head's own conversation"),
        "and names no session: there is one drawing and it is not ready yet:\n{first}"
    );
    assert!(
        a.sessions_host.borrow().is_none(),
        "the frame did not wait for a stack to be built"
    );
    assert!(
        a.sessions_list(100, 40).is_none(),
        "there is no layer to ask yet"
    );

    // The build lands: a real stack, with the binary's layers at the bottom.
    let mut stack = Stack::discover(None, Some(&workspace), None, Arc::new(RanoLoader));
    let failed = letibot_builtins::install(&mut stack);
    assert!(failed.is_empty(), "every built-in loads: {failed:?}");
    tx.send(Host::with_stack(stack, workspace))
        .expect("a receiver");
    let second = a.picker_lines(100).join("\n");
    assert!(
        a.sessions_host.borrow().is_some(),
        "the frame that followed took the stack the thread built"
    );
    assert!(
        a.sessions_list(100, 40).is_some(),
        "and the pane is now the layer's drawing"
    );
    assert!(
        second.contains("the head's own conversation"),
        "which names the session:\n{second}"
    );
    assert!(
        !second.contains(letibot_plugin::sessions::LOADING),
        "and no longer says it is building:\n{second}"
    );
}

/// And the build really is on another thread: the first frame returns with no stack and the work
/// in flight, and the stack it produces is the one the pane goes on to ask.
#[test]
fn the_head_asks_for_its_host_off_the_drawing_thread() {
    let mut a = a_head_with_a_session();
    // A folder of the test's own, so the build reads nothing of the operator's: absent directories
    // are empty scopes, and the binary's own layers are all this stack will hold.
    let workspace = std::env::temp_dir().join(format!(
        "letibot-head-build-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&workspace).expect("a folder");
    a.sessions[0].wiring.workspace = workspace.display().to_string();

    let _ = a.plugin_host();
    assert!(
        a.sessions_host.borrow().is_none(),
        "the first ask drew without a stack"
    );
    assert!(
        a.host_build.borrow().is_some(),
        "and the stack is being built somewhere else"
    );
    assert!(
        a.wait_for_host_build(Duration::from_secs(300)),
        "the build lands"
    );
    assert!(
        a.sessions_list(100, 40).is_some(),
        "and the layer answers the pane"
    );
    std::fs::remove_dir_all(&workspace).ok();
}
