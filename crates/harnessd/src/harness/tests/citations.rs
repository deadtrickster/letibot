//! A reply's citations, read from the file through the session's backend and kept.

use super::*;

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn published(h: &Harness) -> Vec<Vec<letibot_sessionlog::Citation>> {
    h.hub
        .retained()
        .into_iter()
        .filter_map(|e| match e.event {
            letibot_sessionlog::SessionEvent::Citations { citations, .. } => Some(citations),
            _ => None,
        })
        .collect()
}

/// The lines are read when the reply lands and the snapshot is what comes back - a reply
/// published again (a restore, a fork's carry) shows what it cited when it was written, not the
/// file as it is now; a reply that cites nothing publishes nothing.
#[test]
fn a_citation_is_read_once_and_kept_for_the_reply() {
    let Some(gguf) = crate::vocab_gguf() else {
        return;
    };
    let dir = Scratch(letibot_sessionlog::testing::scratch_root().join(format!(
        "cite-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    )));
    std::fs::create_dir_all(dir.0.join("flow")).unwrap();
    std::fs::write(
        dir.0.join("flow/a.go"),
        "package a\n\nfunc A() {}\nfunc B() {}\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = "s-cite".into();
    cfg.vocab_gguf = Some(gguf);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let h = Harness::open(&parts, cfg, Hub::new("s-cite")).expect("the session opens");

    let reply = TranscriptItem::Assistant {
        text: "Here:\n\n```flow/a.go:3-4\n```\n".into(),
        tool_calls: Vec::new(),
        truncated: false,
    };
    h.publish_citations("t.1", &reply);
    let first = published(&h);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0][0].lines, vec!["func A() {}", "func B() {}"]);
    assert_eq!(first[0][0].error, None);

    std::fs::write(dir.0.join("flow/a.go"), "package a\n\nfunc A2() {}\n").unwrap();
    h.publish_citations("t2.1", &reply);
    let again = published(&h);
    assert_eq!(again.len(), 2);
    assert_eq!(
        again[1][0].lines,
        vec!["func A() {}", "func B() {}"],
        "the carried reply shows what it cited when it was written"
    );

    h.publish_citations(
        "t.2",
        &TranscriptItem::Assistant {
            text: "No citations here.\n\n```go\nfunc x() {}\n```\n".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    assert_eq!(
        published(&h).len(),
        2,
        "a reply citing nothing publishes nothing"
    );
}

/// A pull request the session opened is watched without being asked (`pr_watch`): the five
/// watches are armed as the session's monitors, and the sentence names them. `gh` is a stub that
/// never answers, so nothing reaches GitHub; an arming that runs twice arms nothing new.
#[test]
fn an_opened_pull_request_gets_its_watches() {
    // The seat this test needs seats a process host: `leticode` plus `allow_bash` opens on a whole-host backend, which
    // needs a delegated cgroup v2 subtree, and on a box without one `open` refuses. That is ABSENT APPARATUS reported as a
    // failed assertion, so it is said here rather than going red over a fact that is nobody's diff.
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let Some(gguf) = crate::vocab_gguf() else {
        return;
    };
    let dir = Scratch(letibot_sessionlog::testing::scratch_root().join(format!(
        "prw-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    )));
    std::fs::create_dir_all(&dir.0).unwrap();
    let gh = dir.0.join("gh");
    // `[ $# -eq 0 ] && exit 0`, because the real stub sleeps five seconds: `write_stub`'s probe
    // runs it with no arguments, and a probe that slept would be the test's own clock.
    letibot_tools::testing::write_stub(&gh, "#!/bin/sh\n[ $# -eq 0 ] && exit 0\nsleep 5\n");
    // The stub is this session's `gh` for the whole test: the one env lock is held from here to
    // the end, so no parallel test moves `LETIBOT_GH` (or `HOME`) between the GitHub condition's
    // constructor and the session's own reads, and the value is put back even if an assertion
    // below panics.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("LETIBOT_GH", &gh);
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.seat = crate::config::Seat::Leticode;
    // The operator's own sessions run with `--bash`, which is what seats `monitor`.
    cfg.allow_bash = true;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = "s-prw".into();
    cfg.vocab_gguf = Some(gguf);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let h = Harness::open(&parts, cfg, Hub::new("s-prw")).expect("the session opens");
    let said = h.watch_opened_pr("https://github.com/o/r/pull/7", 7);
    assert!(said.contains("is now watched for you"), "{said}");
    let live: Vec<String> = h
        .monitors()
        .expect("a session with a process host has monitors")
        .live_names();
    assert_eq!(
        live,
        vec!["pr-7".to_string()],
        "one watch for the pull request"
    );
    let again = h.watch_opened_pr("https://github.com/o/r/pull/7", 7);
    assert!(
        !again.contains("is now watched"),
        "nothing new to arm: {again}"
    );
}
