//! An attach that starts a stopped folder's daemon asks for the placement the session's row
//! records. One test in this binary: a start reads the environment, so the fixture sets it once,
//! before any thread that reads it exists.

use letibot_bridge::tools::Bridge;
use letibot_tokencore::store::{SessionRecord, Store};

const SESSION: &str = "s-reattach-placed";

#[test]
fn an_attach_starts_the_daemon_where_the_session_last_ran() {
    let dir = letibot_sessionlog::testing::scratch("attach-keeps-placement");
    let (home, rundir, bin, worktree) = (
        dir.join("home"),
        dir.join("run"),
        dir.join("bin"),
        dir.join("ws"),
    );
    for d in [&home, &rundir, &bin, &worktree] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let worktree = worktree.canonicalize().expect("the worktree");
    // The daemon that is started: it keeps its argv and never binds.
    let argv = dir.join("argv");
    letibot_tools::testing::write_stub(
        &bin.join("harnessd"),
        &format!(
            "#!/bin/sh\n[ $# -eq 0 ] && exit 0\necho \"$*\" > '{}'\nexit 3\n",
            argv.display()
        ),
    );
    let room = bin.join("room");
    letibot_tools::testing::write_stub(&room, "#!/bin/sh\nexit 0\n");
    let store = dir.join("rows.db");
    // SAFETY: one test in this binary, set before any thread reads the environment, and every
    // path is the fixture's.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("XDG_RUNTIME_DIR", &rundir);
        std::env::set_var("LETIBOT_BIN", &bin);
        std::env::set_var("LETIBOT_ROOM_SUPERVISOR", &room);
        std::env::set_var(letibot_paths::LOGS_ROOT, dir.join("logs"));
        std::env::set_var("LETIBOT_STORE", &store);
        std::env::remove_var("LETIBOT_SOCKET");
        std::env::remove_var("LETIBOT_LOG");
    }
    let rows = Store::open(&store).expect("a store");
    rows.put_session(&SessionRecord {
        id: SESSION.into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: worktree.display().to_string(),
        owner: "fixture".into(),
        approvers: vec![],
        role: None,
        parent_session_id: None,
    })
    .expect("the row");

    let started_with = |recorded: &str| {
        rows.set_session_placement(SESSION, recorded)
            .expect("the placement");
        let _ = std::fs::remove_file(&argv);
        let e = Bridge::new()
            .attach(&worktree.display().to_string(), SESSION, false)
            .expect_err("the stub never binds");
        std::fs::read_to_string(&argv).unwrap_or_else(|_| panic!("no daemon was started: {e}"))
    };

    let args = started_with("host:lubuntu2");
    assert!(args.contains("--host lubuntu2"), "{args}");
    assert!(!args.contains("--where"), "{args}");

    let args = started_with("host:lubuntu2:vm");
    assert!(
        args.contains("--host lubuntu2") && args.contains("--where firecode"),
        "{args}"
    );

    let args = started_with("firecode");
    assert!(
        args.contains("--where firecode") && !args.contains("--host"),
        "{args}"
    );

    let args = started_with("host");
    assert!(
        !args.contains("--host") && !args.contains("--where"),
        "{args}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
