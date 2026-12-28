//! The helpers, run: a spawned child sees no door, and the guard puts back what it changed.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use letibot_testenv::{EnvGuard, command, daemon, isolate};

/// How long a test here waits for the env lock before it FAILS and names the lock. Every acquisition
/// the two lock-shaped tests make is bounded by it: a regression that deadlocks fails in seconds
/// instead of hanging until the harness kills the binary (measured on lab1x1: two of these ran
/// past 60 s to the 1 h timeout).
const BOUND: Duration = Duration::from_secs(10);

/// One test of this file at a time. They share one process-wide lock, and `the_read_side_…` holds
/// the READ side across a wait of its own: on Linux the lock is write-preferring, so a reader that
/// arrives while a writer WAITS blocks behind it, and a sibling test's `EnvGuard::lock()` would pin
/// that reader - and, through it, the test waiting on the reader (measured on lab1x1: two of these
/// hung to the 1 h timeout). Alone, each test is the lock's only user, which is the only condition
/// under which "two readers overlap" can be measured.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

fn child_env(cmd: &mut std::process::Command) -> String {
    let out = cmd.output().expect("env runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_command_carries_no_door_but_keeps_the_apparatus_and_what_the_test_sets() {
    let _alone = alone();
    let mut g = EnvGuard::lock();
    g.set("LETIBOT_SOCKET", "/operator/live.sock")
        .set("LETIBOT_SESSION", "s-live")
        .set("LETIBOT_VOCAB_GGUF", "/models/v.gguf")
        .set(letibot_paths::REFUSE_DEFAULT_STORE, "1")
        .set(letibot_paths::NO_CLAUDE_CODE, "1");
    let said = child_env(&mut command("env"));
    assert!(!said.contains("/operator/live.sock"), "{said}");
    assert!(!said.contains("LETIBOT_SESSION="), "{said}");
    assert!(said.contains("LETIBOT_VOCAB_GGUF=/models/v.gguf"), "{said}");
    // The store guard is kept, not dropped: a daemon a test starts is under test too.
    assert!(
        said.contains(&format!("{}=1", letibot_paths::REFUSE_DEFAULT_STORE)),
        "{said}"
    );
    assert!(
        said.contains(&format!("{}=1", letibot_paths::NO_CLAUDE_CODE)),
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
    let _alone = alone();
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
/// the recursive read the standard library warns can deadlock behind a waiting writer. Every wait
/// here is bounded by [`BOUND`]: a regression says "within the bound" and fails, it does not hang.
#[test]
fn the_read_side_is_shared_and_a_writer_waits_for_every_reader() {
    use std::sync::mpsc;

    let _alone = alone();
    let (held_tx, held_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let first = std::thread::spawn(move || {
        let _reader = EnvGuard::read_within(BOUND).expect("the first read side within the bound");
        held_tx.send(()).expect("the test is still listening");
        release_rx
            .recv_timeout(BOUND)
            .expect("never released within the bound: the env lock deadlocked");
    });
    held_rx
        .recv_timeout(BOUND)
        .expect("the first reader did not take the read side within the bound");
    // This thread gets the read side while the other one holds it: shared, not exclusive.
    let second = EnvGuard::read_within(BOUND).expect(
        "the second read side within the bound while the first is held: \
         a writer was waiting, so the readers were pinned",
    );

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let _g = EnvGuard::lock_within(BOUND)
            .expect("the writer got in within the bound once every reader let go");
        entered_tx.send(()).expect("the test is still listening");
    });
    // A writer must NOT get in while both read sides are held: 200 ms of silence is the
    // measurement, and the writer's own wait is bounded, so a regression here fails either way.
    assert!(
        entered_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "a writer entered while two read sides were held"
    );
    drop(second);
    release_tx
        .send(())
        .expect("the first reader is still listening");
    entered_rx
        .recv_timeout(BOUND)
        .expect("the writer did not run within the bound once every reader let go");
    writer.join().expect("the writer finished");
    first.join().expect("the first reader finished");
}

#[test]
fn isolate_takes_the_doors_off_and_moves_the_xdg_dirs() {
    let _alone = alone();
    {
        let _g = EnvGuard::lock_within(BOUND).expect("the env lock free within the bound");
        // SAFETY: under the guard. Set outside it, so nothing puts it back after `isolate`.
        unsafe { std::env::set_var("LETIBOT_PROVIDERS", "/operator/providers.toml") };
    }
    let dir = isolate();
    let _g = EnvGuard::lock_within(BOUND).expect("the env lock free again within the bound");
    assert_eq!(std::env::var_os("LETIBOT_PROVIDERS"), None);
    let config = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from);
    assert_eq!(config, Some(dir.join("config")));
}

/// The bounded doors answer `None` instead of hanging when the lock is held, and take it when it
/// is free: the shape the tests above rely on, measured rather than assumed.
#[test]
fn the_bounded_doors_give_up_rather_than_hang() {
    let _alone = alone();
    let held = EnvGuard::lock_within(BOUND).expect("free to begin with");
    assert!(
        EnvGuard::lock_within(Duration::from_millis(30)).is_none(),
        "a second writer must give up within the bound while the first holds the lock"
    );
    assert!(
        EnvGuard::read_within(Duration::from_millis(30)).is_none(),
        "a reader must give up within the bound while a writer holds the lock"
    );
    drop(held);
    let read = EnvGuard::read_within(BOUND).expect("the read side within the bound once free");
    drop(read);
    let _again = EnvGuard::lock_within(BOUND).expect("the write side within the bound once free");
}
