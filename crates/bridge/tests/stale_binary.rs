//! A bridge refuses start and attach only when the binary at its path is a DIFFERENT BUILD: an
//! install of the same commit is a new file with the same stamp, and nothing to restart for.
//! This test replaces its own executable, so it compares a real binary's bytes with the stamp the
//! build baked into them.

use std::path::PathBuf;

use letibot_bridge::tools::Bridge;

/// The running executable moved aside and another file put at its path, as an install does. Put
/// back on drop, so a failed assertion leaves the build as it was.
struct Replaced {
    exe: PathBuf,
    aside: PathBuf,
}

impl Replaced {
    /// `bytes` as the new file at this executable's path; `None` is this build's own bytes, which
    /// is what installing the same commit again puts there.
    fn now(bytes: Option<&[u8]>) -> Replaced {
        let exe = std::env::current_exe().expect("this test's executable");
        let aside = exe.with_extension("running");
        let content = match bytes {
            Some(bytes) => bytes.to_vec(),
            None => std::fs::read(&exe).expect("this build's own bytes"),
        };
        std::fs::rename(&exe, &aside).expect("move the running file aside");
        std::fs::write(&exe, content).expect("a file at the path");
        Replaced { exe, aside }
    }
}

impl Drop for Replaced {
    fn drop(&mut self) {
        let _ = std::fs::rename(&self.aside, &self.exe);
    }
}

/// The scratch a bridge fixture needs: a folder, a bin dir and a store nobody else uses.
fn fixture() -> PathBuf {
    let scratch = letibot_sessionlog::testing::scratch_root()
        .join(format!("lb-stale-{}", std::process::id()));
    std::fs::create_dir_all(scratch.join("bin")).expect("scratch");
    // SAFETY: one test in this binary, set before any thread reads the environment. No daemon
    // binary and no store of the operator's can be reached from here.
    unsafe {
        std::env::set_var("LETIBOT_BIN", scratch.join("bin"));
        std::env::set_var("LETIBOT_STORE", scratch.join("store"));
        std::env::set_var("XDG_DATA_HOME", scratch.join("data"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&scratch),
        );
        std::env::set_var("XDG_RUNTIME_DIR", scratch.join("run"));
        std::env::remove_var("LETIBOT_SOCKET");
    }
    scratch
}

#[test]
fn an_install_of_the_same_build_does_not_refuse_and_a_different_one_does() {
    let scratch = fixture();
    let folder = scratch.display().to_string();
    let bridge = Bridge::new();

    // The same build, installed again: every byte is what was running, and every Claude seat that
    // was sent to `/mcp` by the inode comparison was sent for nothing.
    {
        let _replaced = Replaced::now(None);
        assert_eq!(
            letibot_bridge::exe_stamp::refuse_if_replaced(),
            Ok(()),
            "the same build at the same path is not a stale bridge"
        );
        let said = bridge
            .attach(&folder, "s-0123456789abcdef", true)
            .expect_err("there is no daemon in this folder");
        assert!(
            !said.contains("build installed at"),
            "an install of this build must not be called stale: {said}"
        );
        let started = bridge
            .start(
                &folder,
                "a brief",
                None,
                "writes-allowed",
                None,
                Some(false),
                None,
            )
            .expect_err("a bin dir with no harnessd starts nothing");
        assert!(
            !started.contains("build installed at"),
            "an install of this build must not be called stale: {started}"
        );
    }

    // A different build at the path. The refusal names both builds, because the person reading it
    // is deciding whether to type `/mcp` over a conversation.
    {
        let other = b"\x7fELF a file a build would never write\nLETIBOT_BUILD_STAMP=[v0.0.0+0123456789abcdef0123456789abcdef01234567];\n";
        let _replaced = Replaced::now(Some(other));
        let said = letibot_bridge::exe_stamp::refuse_if_replaced()
            .expect_err("a binary of another build is stale");
        assert!(
            said.contains("build installed at")
                && said.contains("v0.0.0+0123456789abcdef0123456789abcdef01234567")
                && said.contains("Restart the MCP server"),
            "the refusal names the build on disk and the way out: {said}"
        );
        let attach = bridge
            .attach(&folder, "s-0123456789abcdef", true)
            .expect_err("a stale bridge does not attach");
        assert!(
            attach.contains("build installed at") && attach.contains("Restart"),
            "the door says the build is stale and to restart: {attach}"
        );
        let start = bridge
            .start(
                &folder,
                "a brief",
                None,
                "writes-allowed",
                None,
                Some(false),
                None,
            )
            .expect_err("a stale bridge does not start a session");
        assert!(start.contains("build installed at"), "{start}");
    }

    let _ = std::fs::remove_dir_all(&scratch);
}
