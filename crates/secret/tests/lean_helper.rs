//! The helper binaries as a tool call runs them: inside a 64 MiB cgroup, and with a card to answer.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use letibot_sessionlog::Registry;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::server::serve_registry;

const ASKPASS: &str = env!("CARGO_BIN_EXE_letibot-askpass");
const SECRET: &str = env!("CARGO_BIN_EXE_letibot-secret");

/// Half the tool call's default cap: the helper has to start well inside it.
const MOST_RSS_KIB: i64 = 32 * 1024;

/// Peak resident set of one run of `program`, in KiB, from the kernel's own accounting.
#[cfg(target_os = "linux")]
#[expect(
    clippy::zombie_processes,
    reason = "wait4 reaps the child, because it also returns the rusage"
)]
fn peak_rss_kib(program: &str, args: &[&str]) -> (i64, std::process::ExitStatus) {
    use std::os::unix::process::ExitStatusExt;
    let child = letibot_testenv::command(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the helper starts");
    let mut status = 0;
    // SAFETY: an all-zero rusage is a valid value, and wait4 fills it for our own child.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: the pid is our child, not yet reaped, and both pointers are to live locals.
    let got = unsafe { libc::wait4(child.id() as i32, &mut status, 0, &mut usage) };
    assert_eq!(got, child.id() as i32, "wait4 reaps the helper");
    (usage.ru_maxrss, std::process::ExitStatus::from_raw(status))
}

/// `sudo -A` starts the helper inside the tool call's cgroup. Outside a session it refuses at once,
/// which is the cheapest whole start: the libraries loaded and `main` run.
#[cfg(target_os = "linux")]
#[test]
fn both_helpers_start_well_inside_a_tool_calls_memory_cap() {
    for (program, args) in [(ASKPASS, vec!["[sudo] password:"]), (SECRET, vec!["probe"])] {
        let (kib, status) = peak_rss_kib(program, &args);
        assert_eq!(
            status.code(),
            Some(1),
            "{program} refuses outside a session"
        );
        assert!(
            kib < MOST_RSS_KIB,
            "{program} peaked at {kib} KiB; a tool call's default cap is 65536"
        );
    }
}

/// The probe raises a card and prints only the digest: the word is in no stream it writes.
#[test]
fn the_probe_prints_the_digest_of_the_answer_and_never_the_word() {
    let socket =
        letibot_sessionlog::testing::scratch("letibot-secret-probe").with_extension("sock");
    let registry = Registry::of(Hub::new("s"));
    let server = serve_registry(registry.clone(), &socket).expect("bind");
    let caps = Caps {
        can_decide: true,
        ..Caps::default()
    };
    let (mut head, _hello, reader) =
        HeadClient::attach(&socket, "s", 0, "tui", "dead", caps).expect("head attach");
    let (tx, events) = channel::<Inbound>();
    std::thread::spawn(move || pump(reader, tx));

    let child = letibot_testenv::command(SECRET)
        .args(["probe", "--for", "door check"])
        .env("LETIBOT_SOCKET", &socket)
        .env("LETIBOT_SESSION", "s")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the probe starts");

    let word = "dummy-orange-42";
    let deadline = Instant::now() + Duration::from_secs(60);
    let for_what = loop {
        if let Ok(inbound) = events.recv_timeout(Duration::from_millis(10))
            && let ServerFrame::Event(envelope) = inbound.frame()
            && let SessionEvent::SecretRequested {
                req_id, for_what, ..
            } = envelope.event
        {
            head.secret_keeping(&req_id, Some(word.to_string()), None)
                .expect("the card is answered");
            break for_what;
        }
        assert!(Instant::now() < deadline, "no card was raised");
    };
    let out = child.wait_with_output().expect("the probe ends");
    server.shutdown();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the probe failed: {stderr}");
    assert_eq!(for_what, "door check", "the card's first line");
    assert_eq!(
        stdout,
        format!("sha256:{}\n", letibot_secret::probe_digest(word))
    );
    assert!(!stdout.contains(word) && !stderr.contains(word));
}
