//! The launcher and the daemon read one providers.toml: the path `scripts/letibot` derives in
//! bash is the one `letibot_paths` gives every Rust reader, under the same environment.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn scratch() -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-launcher-paths-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// The path `letibot --status` names when no local model has a home.
fn launcher_providers(dir: &Path, vars: &[(&str, &OsString)]) -> PathBuf {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/letibot")
        .canonicalize()
        .expect("the launcher script is in this repository");
    let (bin, home, run, ws) = (
        dir.join("bin"),
        dir.join("home"),
        dir.join("run"),
        dir.join("ws"),
    );
    for d in [&bin, &home, &run, &ws] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    letibot_tools::testing::write_stub(&bin.join("harnessd"), "#!/bin/sh\nexit 1\n");
    // The launcher asks the multicall for this folder's socket.
    let multi = bin.join("letibot-multi");
    letibot_tools::testing::copy_exec(
        &multi,
        std::path::Path::new(env!("CARGO_BIN_EXE_letibot-multi")),
    );
    let mut cmd = letibot_testenv::command("bash");
    cmd.arg(&script)
        .arg("--status")
        .current_dir(&ws)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &run)
        .env("LETIBOT_BIN", &bin)
        .env("LETIBOT_ROOM_SOCKET", dir.join("room/room.sock"));
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("the launcher runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let at = text
        .lines()
        .find_map(|l| l.split_once("block in ").map(|(_, rest)| rest))
        .and_then(|rest| rest.split(';').next())
        .unwrap_or_else(|| {
            panic!(
                "no providers path in `letibot --status`:\n{text}\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
    PathBuf::from(at)
}

#[test]
fn launcher_and_daemon_resolve_same_providers_file() {
    let dir = scratch();
    let home = OsString::from(dir.join("home"));
    let xdg = OsString::from(dir.join("xdg"));
    let alt = OsString::from(dir.join("alt/providers.toml"));
    let empty = OsString::new();
    type Case<'a> = (&'a str, Vec<(&'a str, &'a OsString)>, Option<&'a OsString>);
    let cases: [Case; 3] = [
        (
            "XDG_CONFIG_HOME",
            vec![("XDG_CONFIG_HOME", &xdg)],
            Some(&xdg),
        ),
        ("LETIBOT_PROVIDERS", vec![("LETIBOT_PROVIDERS", &alt)], None),
        (
            "empty XDG_CONFIG_HOME",
            vec![("XDG_CONFIG_HOME", &empty)],
            Some(&empty),
        ),
    ];
    for (name, vars, xdg_config_home) in cases {
        let env = letibot_paths::Env {
            xdg_config_home: xdg_config_home.cloned(),
            xdg_data_home: None,
            home: Some(home.clone()),
        };
        let daemon = letibot_paths::providers_file_in(&env).expect("a config dir");
        assert_eq!(launcher_providers(&dir, &vars), daemon, "{name}");
    }
}

/// A data dir too deep for `sun_path` (104 bytes on macOS, 108 on Linux) puts the room's socket in
/// a short directory of its own under `/tmp`; the launcher derives that in bash before it starts
/// anything and the coordinator binds what `letibot_room::socket_path` gives it. The two must be
/// one path, byte for byte - a disagreement is a room that looks dead to every session.
#[test]
fn launcher_and_daemon_derive_one_short_room_socket() {
    let dir = scratch();
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/letibot")
        .canonicalize()
        .expect("the launcher script is in this repository");
    // The short root has to be SHORT ITSELF - this fixture's own `dir` is not, and on macOS
    // neither is `$TMPDIR` - so it is a name of its own under `/tmp`, gone with the test.
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let short = PathBuf::from(format!("/tmp/lt-short-{}", std::process::id()));
    let _gone = Gone(short.clone());
    let (bin, home, run, ws) = (
        dir.join("bin"),
        dir.join("home"),
        dir.join("run"),
        dir.join("ws"),
    );
    for d in [&bin, &home, &run, &ws] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    letibot_tools::testing::write_stub(&bin.join("harnessd"), "#!/bin/sh\nexit 1\n");
    letibot_tools::testing::copy_exec(
        &bin.join("letibot-multi"),
        Path::new(env!("CARGO_BIN_EXE_letibot-multi")),
    );
    // Every component is far under a filename's own limit; the path as a whole is past `sun_path`.
    let mut deep = dir.join("deep");
    for n in 0..12 {
        deep = deep.join(format!("room-socket-long-path-{n}"));
    }
    let data_dir = deep.join("letibot");
    let direct = data_dir.join(format!("room-{}.sock", letibot_room::host_key()));
    assert!(
        !letibot_room::socket_path_fits(&direct),
        "the fixture must be past sun_path: {}",
        direct.display()
    );
    // `--room --stop` with no `LETIBOT_ROOM_SOCKET` and nothing serving prints the socket it
    // looked at, so the derivation is the only thing the answer carries.
    let out = letibot_testenv::command("bash")
        .arg(&script)
        .args(["--room", "--stop"])
        .current_dir(&ws)
        .env_clear()
        // `/usr/sbin` on it: macOS's `scutil` is what the launcher and `host_name` both ask first.
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &run)
        .env("LETIBOT_BIN", &bin)
        .env("XDG_DATA_HOME", &deep)
        .env("LETIBOT_ROOM_SHORT_DIR", &short)
        .output()
        .expect("the launcher runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let printed = text
        .lines()
        .find_map(|l| l.strip_prefix("no room on this box ("))
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or_else(|| {
            panic!(
                "no derived socket in `letibot --room --stop`:\n{text}\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
    let want = {
        // The same door the launcher was handed: the coordinator is a child of the launcher, so
        // both derive from one `$LETIBOT_ROOM_SHORT_DIR`.
        let mut env = letibot_testenv::EnvGuard::lock();
        env.set("LETIBOT_ROOM_SHORT_DIR", &short);
        let want = letibot_room::socket_path(&data_dir, &letibot_room::host_key());
        drop(env);
        want
    };
    assert_eq!(
        PathBuf::from(printed),
        want,
        "the launcher and the room crate must derive one socket"
    );
    assert!(
        letibot_room::socket_path_fits(&want),
        "the derived socket must fit sun_path: {}",
        want.display()
    );
    assert!(
        want.starts_with(short.join(letibot_room::dir_digest(&data_dir))),
        "under the short dir keyed by the data dir: {}",
        want.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
