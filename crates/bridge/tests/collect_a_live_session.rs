//! `leticode_collect` of a session this box still records as running. The id is the caller's and a
//! collect ends in a sweep of the checkout that session works in, so the row this box keeps is
//! asked before the door reaches the host. One test: the store, the hosts file and the ssh program
//! it reads are process facts, set before the bridge exists.

use std::path::{Path, PathBuf};

use letibot_bridge::tools::{self, Bridge};
use letibot_tokencore::store::{OwnerKind, OwnerRow, OwnerState, Store};
use serde_json::json;

/// A scratch directory this file owns, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-bridge-collect-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        Scratch(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The row this box keeps for the session the collect names, in `state`.
fn row(store: &Path, state: OwnerState, repo: &Path) {
    Store::open(store)
        .expect("a store of this test's own")
        .put_owner(&OwnerRow {
            state,
            ..OwnerRow::live(
                "s-01abcdef",
                OwnerKind::Package,
                Some(repo.display().to_string()),
                1_700_000_000_000,
            )
        })
        .expect("the owner row lands");
}

#[test]
fn a_collect_of_a_session_this_box_still_holds_live_is_refused_before_the_host() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).expect("the folder the branch comes home to");
    // A real repository, so the collect's own first step passes and the only thing that can hold
    // it back is the row under test.
    let git = |args: &[&str]| {
        let out = letibot_tools::testing::git(&repo)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    letibot_tools::testing::repo_config(&repo);
    std::fs::write(repo.join("README"), b"the first commit\n").expect("a file");
    git(&["add", "README"]);
    git(&["commit", "-q", "-m", "the first commit"]);

    // A host the door would accept by name, and an `ssh` that says so if it is reached: the point
    // of the refusal is that it happens BEFORE the connection, so the marker is the assertion.
    let hosts = root.join("hosts.toml");
    std::fs::write(
        &hosts,
        "# Written by crates/bridge/tests/collect_a_live_session.rs.\n\
         [host.lab2x1]\nhostname = \"lab2x1.invalid\"\n",
    )
    .expect("hosts.toml");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("a bin directory");
    let reached = root.join("ssh-was-called");
    letibot_tools::testing::write_stub(
        &bin.join("ssh"),
        &format!(
            // The guard is for `write_stub` itself: it runs the stub once to close its ETXTBSY
            // window, and that run is not the door reaching the host.
            "#!/bin/bash\n\
             [ -n \"${{LETIBOT_STUB_PROBE:-}}\" ] && exit 0\n\
             : > '{}'\n\
             echo 'ssh: the door reached the host' >&2\n\
             exit 255\n",
            reached.display()
        ),
    );
    // The two facts a connection is refused without, so the only thing between this door and that
    // ssh is the check under test.
    let config = root.join("config/letibot");
    std::fs::create_dir_all(config.join("keys")).expect("the keys directory");
    std::fs::write(config.join("keys/lab2x1"), b"a fixture key").expect("the key");
    std::fs::write(
        config.join("known_hosts"),
        "lab2x1.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n",
    )
    .expect("the host key");

    let store = root.join("sessions.db");
    row(&store, OwnerState::Live, &repo);

    // SAFETY: this test binary is one test, and these are set before the bridge exists. `HOME` and
    // the XDG directories are here so nothing of the operator's decides an answer this file asserts.
    unsafe {
        std::env::set_var("HOME", root);
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        );
        std::env::set_var("LETIBOT_STORE", &store);
        std::env::set_var("LETIBOT_HOSTS", &hosts);
        std::env::set_var("LETIBOT_SSH", bin.join("ssh"));
    }

    let bridge = Bridge::new().with_names(&store, &repo);
    let asked = json!({
        "session": "s-01abcdef",
        "host": "lab2x1",
        "folder": repo.display().to_string(),
    });
    let refused = tools::call(&bridge, "leticode_collect", &asked)
        .expect_err("this box's own record says the session is still running");
    assert!(
        refused.contains("`live`") && refused.contains("leticode_stop"),
        "the refusal names the row that held the sweep and the door that settles it: {refused}"
    );
    assert!(
        !reached.exists(),
        "the door reached ssh for a session this box still holds live: {refused}"
    );

    // The row is the refusal and nothing else is: settled, the same call goes on to the host.
    row(&store, OwnerState::Closed, &repo);
    let said = tools::call(&bridge, "leticode_collect", &asked);
    assert!(
        !said
            .as_ref()
            .err()
            .is_some_and(|e| e.contains("this box's own record")),
        "a settled session is refused by the record of a live one: {said:?}"
    );
    assert!(
        reached.exists(),
        "with the row settled the collect reaches the host: {said:?}"
    );
}
