//! A job that outgrows its memory cap on a host with NO kernel memory controller is ended by the
//! watcher, and its end says the number it reached and the cap it was held to.
//!
//! R448: on mac1-4 a `bash` job (`while :; do a.append('x'*10_000_000); done`, no `memory`
//! argument) ran 1h44m and grew until macOS killed the session. The tool's memory caps never
//! applied once, because every one of them is `memory.max` in a cgroup and macOS has no cgroups:
//! `cap_memory` returned `Err`, the job ran `NotAsked`, and nothing read its memory.
//!
//! The tree under test is [`ProcessGroups`] — the tree macOS runs on, built here with
//! `probe_under` so the same code path runs on a Linux box that has a cgroup of its own. The two
//! tests are the two halves of the report: the job that passes its cap is ended *and says so*, and
//! the job that stays under it is left alone while its memory is still read.
//!
//! Both are red without the watcher, and the two were measured separately with the source
//! switched back: with the poller off, the first job runs to completion holding 200 MB past a
//! 64 MiB cap (`Exited { code: 0 }` — nothing enforces a number no kernel is holding) and the
//! second is never measured while it lives, because the only reader this tree had runs at the
//! settle and reads `memory.current` — a file only a cgroup has.

#![cfg(unix)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use letibot_tools::exec::{
    HostProcesses, JobId, JobState, JobView, MemoryCap, ProcessGroups, ProcessHost, ScopeKind,
    ScopeTree, SpawnRequest, Waited,
};

/// 200 MB, held for four seconds: past a 64 MiB cap by three times over, under a 512 MiB one by
/// more than half, and alive long enough that a watcher on a one-second tick sees it either way.
const EAT_200MB_AND_HOLD: &str =
    "awk 'BEGIN { s = sprintf(\"%200000000s\", \"\"); print length(s); system(\"sleep 4\") }'";

const MIB: u64 = 1 << 20;

/// A host on the tree macOS runs on: the host, the same tree for the test to read through, and
/// the temp dir that roots it (kept alive by the caller).
fn mac_like_host(tag: &str) -> (HostProcesses, ProcessGroups, PathBuf) {
    let parent = std::env::temp_dir().join(format!("letibot-memcap-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&parent).expect("a temp parent for the tree");
    let tree = ProcessGroups::probe_under(&parent).expect("a process-group tree");
    let reader = tree.clone();
    let host = HostProcesses::with_tree(std::env::temp_dir(), Box::new(tree));
    (host, reader, parent)
}

/// The host we are testing has no kernel memory controller, which is the whole point: a cap here
/// is a number in a file and a promise the daemon keeps itself. Should this ever run on a tree
/// whose caps the kernel holds, it would prove nothing — so it fails rather than passing quietly.
fn assert_nothing_enforces(reader: &ProcessGroups) {
    assert!(
        !reader.memory_cap_is_kernel_held(),
        "a process-group tree must not claim the kernel holds its caps"
    );
    assert!(
        reader.memory_caps().is_err(),
        "a process-group tree has no kernel memory controller, and must say so"
    );
}

fn eat(host: &HostProcesses, cap: u64) -> JobId {
    host.spawn(&SpawnRequest {
        command: EAT_200MB_AND_HOLD.into(),
        slug: None,
        cwd: "/".into(),
        scope: ScopeKind::Turn,
        scope_name: None,
        background: false,
        env: Vec::new(),
        tty: false,
        memory: Some(cap),
        env_trailer: false,
    })
    .expect("the eater starts")
}

/// Wait for the job to be settled and hand back its row. Sixty seconds is generous for a loaded
/// CI box and cannot hide a watcher that never fires: the job's own `sleep 4` means that if
/// nothing ends it, it ends itself at four seconds and this wait returns.
fn settled(host: &HostProcesses, id: &JobId) -> JobView {
    let waited = host
        .wait_job(id, Duration::from_secs(60))
        .expect("the wait is answered");
    assert!(
        matches!(waited, Waited::Happened { .. }),
        "the eater must come to an end, one way or the other: {waited:?}"
    );
    host.job(id).expect("the job is there")
}

/// Poll until `f` says something, or the timeout passes. A job's own lifetime is a few seconds,
/// so this is a handful of reads, not a wait worth a condvar for.
fn until<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_job_past_its_cap_is_ended_and_its_end_names_the_cap() {
    let (host, reader, parent) = mac_like_host("over");
    assert_nothing_enforces(&reader);

    let id = eat(&host, 64 * MIB);
    let view = host.job(&id).expect("the job is there");
    assert!(
        matches!(view.memory_cap, MemoryCap::Capped(b) if b == 64 * MIB),
        "the cap the caller gave is the cap the job carries, even where no kernel can hold it: \
         {:?}",
        view.memory_cap
    );

    let view = settled(&host, &id);
    let by = match view.state {
        JobState::Killed { by } => by,
        other => panic!(
            "a job at 200 MB against a 64 MiB cap on a host with no kernel controller must be \
             ended by the watcher; it ended {other:?} instead — the cap was never enforced"
        ),
    };
    assert!(
        by.contains("memory cap"),
        "the ending must say what ended it: {by}"
    );
    assert!(
        by.contains("killed at") && by.contains("cap 64 MiB"),
        "and the number it reached and the cap it was held to, not nothing: {by}"
    );

    // The number in the sentence is the number that was read, and it is on the row as well.
    let used = view.memory.expect(
        "a polled job records what the poller read; a cap kill with no reading behind it is a guess",
    );
    assert!(
        used.current > 64 * MIB,
        "the reading that ended it was past the cap, and says so: {used:?}"
    );

    drop(host);
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn a_job_under_its_cap_is_left_alone_and_still_measured() {
    let (host, reader, parent) = mac_like_host("under");
    assert_nothing_enforces(&reader);

    let id = eat(&host, 512 * MIB);

    // Read it WHILE it runs: on this tree the poller is the only thing that can. The reader that
    // existed before the fix runs at the settle and reads `memory.current` — a file only a cgroup
    // has — so a job on a process-group tree was never measured while it lived, which is half of
    // why the R448 job grew unnoticed for 1h44m.
    let seen = until(Duration::from_secs(30), || {
        host.job(&id)
            .and_then(|v| v.memory)
            .filter(|u| u.peak > 150 * MIB)
    });
    let used = seen.expect(
        "the poller must have read the scope while the job held 200 MB; a cap nobody can see the \
         use against is not a cap anybody can defend",
    );
    assert_eq!(
        used.cap,
        Some(512 * MIB),
        "the cap the scope was given is the cap the reading is shown against"
    );

    // And the job itself is left alone: 200 MB under a 512 MiB cap is a job that finishes.
    let view = settled(&host, &id);
    assert!(
        matches!(view.state, JobState::Exited { code: 0 }),
        "200 MB under a 512 MiB cap is a job that finishes: {:?}",
        view.state
    );
    assert_eq!(
        view.memory.map(|u| u.oom_kills),
        Some(0),
        "a polled tree has no kernel counter to read, and invents none"
    );

    drop(host);
    let _ = std::fs::remove_dir_all(&parent);
}
