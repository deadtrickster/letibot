//! The helpers, run: a spawned child sees no door, and the guard puts back what it changed.

use letibot_testenv::{EnvGuard, command, daemon, isolate};

fn child_env(cmd: &mut std::process::Command) -> String {
    let out = cmd.output().expect("env runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_command_carries_no_door_but_keeps_the_apparatus_and_what_the_test_sets() {
    let mut g = EnvGuard::lock();
    g.set("LETIBOT_SOCKET", "/operator/live.sock")
        .set("LETIBOT_SESSION", "s-live")
        .set("LETIBOT_VOCAB_GGUF", "/models/v.gguf")
        .set(letibot_paths::REFUSE_DEFAULT_STORE, "1");
    let said = child_env(&mut command("env"));
    assert!(!said.contains("/operator/live.sock"), "{said}");
    assert!(!said.contains("LETIBOT_SESSION="), "{said}");
    assert!(said.contains("LETIBOT_VOCAB_GGUF=/models/v.gguf"), "{said}");
    // The store guard is kept, not dropped: a daemon a test starts is under test too.
    assert!(
        said.contains(&format!("{}=1", letibot_paths::REFUSE_DEFAULT_STORE)),
        "{said}"
    );
    let said = child_env(command("env").env("LETIBOT_SOCKET", "/test/own.sock"));
    assert!(said.contains("LETIBOT_SOCKET=/test/own.sock"), "{said}");
}

#[test]
fn a_daemons_argv_names_the_point_a_fixture_stands_at() {
    let cmd = daemon("harnessd");
    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args, ["--mode", "always-ask"]);
}

#[test]
fn the_guard_puts_back_what_it_changed() {
    {
        let _g = EnvGuard::lock();
        // SAFETY: under the guard.
        unsafe {
            std::env::remove_var("TESTENV_A");
            std::env::set_var("TESTENV_B", "before");
        }
    }
    {
        let mut g = EnvGuard::lock();
        g.set("TESTENV_A", "x").set("TESTENV_B", "y");
        g.set("TESTENV_B", "z").remove("TESTENV_B");
    }
    let _g = EnvGuard::lock();
    assert_eq!(std::env::var_os("TESTENV_A"), None);
    assert_eq!(std::env::var("TESTENV_B").ok().as_deref(), Some("before"));
}

/// The shared side: two readers hold the environment at once, and a writer waits for all of them.
/// The readers are on different threads on purpose - taking the read side twice on one thread is
/// the recursive read the standard library warns can deadlock behind a waiting writer.
#[test]
fn the_read_side_is_shared_and_a_writer_waits_for_every_reader() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let held = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (h, r) = (held.clone(), release.clone());
    let first = std::thread::spawn(move || {
        let _reader = EnvGuard::read();
        h.store(true, Ordering::SeqCst);
        while !r.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
    while !held.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // This thread gets the read side while the other one holds it: shared, not exclusive.
    let second = EnvGuard::read();

    let entered = Arc::new(AtomicBool::new(false));
    let e = entered.clone();
    let writer = std::thread::spawn(move || {
        let _g = EnvGuard::lock();
        e.store(true, Ordering::SeqCst);
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !entered.load(Ordering::SeqCst),
        "a writer entered while two read sides were held"
    );
    drop(second);
    release.store(true, Ordering::SeqCst);
    writer
        .join()
        .expect("the writer ran once every reader let go");
    assert!(entered.load(Ordering::SeqCst));
    first.join().expect("the first reader finished");
}

#[test]
fn isolate_takes_the_doors_off_and_moves_the_xdg_dirs() {
    {
        let _g = EnvGuard::lock();
        // SAFETY: under the guard. Set outside it, so nothing puts it back after `isolate`.
        unsafe { std::env::set_var("LETIBOT_PROVIDERS", "/operator/providers.toml") };
    }
    let dir = isolate();
    let _g = EnvGuard::lock();
    assert_eq!(std::env::var_os("LETIBOT_PROVIDERS"), None);
    let config = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from);
    assert_eq!(config, Some(dir.join("config")));
}
