//! The head on a daemon the installed harnessd has replaced: it says so at the handshake and
//! names the restart, rather than answering from the older build in silence.

use super::*;

/// A directory of its own for the socket a placement record is keyed to, removed when done.
fn scratch(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = testing::scratch_root().join(format!(
        "tui-daemon-build-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

#[test]
fn a_head_attached_to_a_daemon_of_another_build_says_so_and_names_the_restart() {
    const RUNNING: &str = "v0.7.2+6c8da04c3a248a5d028f427314f8c1098f3f37bd";
    let dir = scratch("skew");
    let socket = dir.join("d.sock");
    // A real socket the record is keyed to, and the daemon's own word for the build it runs.
    let _listen = std::os::unix::net::UnixListener::bind(&socket).expect("a socket file");
    letibot_sessionlog::placement::write_with_build(&socket, "host", Some(RUNNING))
        .expect("record");

    let mine = crate::daemon_build::mine();
    assert_ne!(RUNNING, mine, "the fixture daemon is another build");
    let mut a = app();
    a.watch_daemon_build(&socket);
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains(RUNNING), "the daemon's build: {said}");
    assert!(said.contains(mine), "this head's build: {said}");
    assert!(
        said.contains("/restart"),
        "the way onto the installed build: {said}"
    );
    let noted = a
        .notes
        .iter()
        .map(|(_, n)| note_lines_unfolded(&a.cfg, n).join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        noted.contains(RUNNING) && noted.contains(mine),
        "the note names both builds: {noted}"
    );
    assert!(noted.contains("/restart"), "and the restart: {noted}");
    assert!(
        a.notes
            .iter()
            .any(|(_, n)| matches!(n, Note::Warned(w) if w.code == "daemon_build_skew")),
        "filed as a warning of its own: {:?}",
        a.notes
    );

    // A daemon that wrote the build this head is: one install, nothing to say.
    letibot_sessionlog::placement::write_with_build(&socket, "host", Some(mine)).expect("record");
    let mut a = app();
    a.watch_daemon_build(&socket);
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    assert!(
        a.notes.is_empty(),
        "nothing to say when both ends run one build: {:?}",
        a.notes
    );
    let _ = std::fs::remove_dir_all(&dir);
}
