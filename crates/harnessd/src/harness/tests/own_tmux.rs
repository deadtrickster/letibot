//! A session's own tmux server, opened by the daemon itself.
//!
//! MEASURED 2026-12-02 on lab2x1: a subagent at `allow-all` ran `tmux kill-server` and took the
//! operator's whole byobu server with it. The door that stops it is one pair in the environment
//! every command of a session carries ([`letibot_tools::exec::tmux`]), and this is the assertion
//! that the opener puts it there - for a subagent's session as much as for the person's.

use super::*;

/// A session opened with a process host on the byte vocabulary, at the point the incident was at:
/// `allow-all`, with `bash`.
fn opened(root: &std::path::Path, sid: &str) -> Harness {
    let mut cfg = Config::for_this_box(root);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.seat = crate::config::Seat::Leticode;
    cfg.allow_bash = true;
    cfg.mode = letibot_tools::mode::Mode::ALLOW_ALL;
    cfg.session_id = sid.into();
    cfg.vocab_gguf = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    Harness::open(&parts, cfg, Hub::new(sid)).expect("the session opens")
}

/// What one of this session's commands receives as `TMUX_TMPDIR`, read inside the process that ran
/// it rather than off a constant.
fn the_tmux_dir_a_command_got(h: &Harness) -> String {
    let mut sink = letibot_tools::events::NullToolSink;
    let call = ToolCall {
        id: "c1".into(),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": "printf '%s' \"$TMUX_TMPDIR\"" }).to_string(),
    };
    let r = h.runtime.invoke("t1", &call, &mut sink);
    assert!(r.is_grounded(), "{}", r.payload);
    r.payload.trim().to_string()
}

/// The session's own directory, computed the way the opener computes it.
fn the_sessions_own_dir(sid: &str) -> std::path::PathBuf {
    let places = letibot_tools::lifecycle::Places::here();
    let (spill, tmp) =
        letibot_tools::lifecycle::session_dirs(&places, sid).expect("the session's directories");
    let chosen = letibot_tools::exec::tmux::own_server_dir(&spill, Some(&tmp));
    std::fs::remove_dir_all(&chosen).ok();
    chosen
}

/// Every session opens with a directory of its own, and a subagent's is its own and not its
/// parent's: the two ids a `task` spawn writes answer two directories, and each command of each
/// session is handed the one for its own session.
#[test]
fn a_session_opens_with_a_tmux_directory_of_its_own_and_a_childs_is_its_own() {
    let Some(_) = a_scope_tree() else {
        return;
    };
    // The owner roots sit under the cache dir, which on a box may be one this user cannot write.
    let own = OwnBox::new("own-tmux", "");
    let root = own.workspace();
    let parent = opened(root, "s-own-tmux");
    let child = opened(root, "s-own-tmux-sub-1");

    let theirs = the_tmux_dir_a_command_got(&parent);
    let theirs_child = the_tmux_dir_a_command_got(&child);
    assert!(
        !theirs.is_empty(),
        "a session's command was handed no `TMUX_TMPDIR`, so a bare `tmux` resolves the operator's \
         socket"
    );
    assert_eq!(
        theirs,
        the_sessions_own_dir("s-own-tmux").display().to_string(),
        "the opener must hand the session its own directory"
    );
    assert_ne!(
        theirs, theirs_child,
        "a subagent's exec environment must not be its parent's, or one `kill-server` ends both"
    );
}

/// A box that cannot make a command a cgroup of its own seats no `bash` and refuses a confined
/// seat, so a test that runs a command or opens one needs the tree.
fn a_scope_tree() -> Option<()> {
    letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().map(|t| t.prune()).is_ok(),
    )
}
