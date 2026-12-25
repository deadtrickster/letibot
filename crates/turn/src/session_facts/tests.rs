use super::*;
use letibot_transcript::{SystemOrigin, ToolCall};

const ROOT: &str = "/home/u/.cache/letibot/gc/box/s-1798116904262715545/wt/peer-seat-facts";

/// Cut from `s-1798116904262715545#t0`: the items that carry the branch, the commit, the jobs,
/// the refusals and the edits, with long bodies shortened.
fn fixture() -> Vec<TranscriptItem> {
    serde_json::from_str(include_str!("../../tests/fixtures/peer-seat-facts-t0.json"))
        .expect("the fixture parses as transcript items")
}

fn rendered() -> String {
    SessionFacts::of(&fixture(), Some(ROOT)).render(FACTS_CAP_CHARS)
}

#[test]
fn the_fixture_yields_branch_base_and_commit() {
    let f = SessionFacts::of(&fixture(), Some(ROOT));
    assert_eq!(f.branch.as_deref(), Some("pk/62715545/peer-seat-facts"));
    assert!(
        f.base
            .as_deref()
            .unwrap_or("")
            .starts_with("`f376fb35a` wire:"),
        "{:?}",
        f.base
    );
    let text = f.render(FACTS_CAP_CHARS);
    assert!(
        text.contains("`cc08f0983` room: forward seat facts")
            && text.contains("6 files changed, 324 insertions(+), 23 deletions(-)"),
        "{text}"
    );
}

#[test]
fn the_fixture_yields_job_endings() {
    let text = rendered();
    let j51 = text
        .lines()
        .find(|l| l.starts_with("- `j51`"))
        .expect("j51 row");
    assert!(
        j51.contains("rcheck-room-lab1x1")
            && j51.contains("signalled 9")
            && j51.contains("64 MiB cap"),
        "{j51}"
    );
    let j53 = text
        .lines()
        .find(|l| l.starts_with("- `j53`"))
        .expect("j53 row");
    assert!(j53.contains("exited 0"), "{j53}");
}

#[test]
fn the_fixture_yields_refusals_with_reasons() {
    let text = rendered();
    assert!(
        text.contains(
            "- `edit` `crates/harnessd/src/room/peering.rs`: steps 1 of 2 replace lines this \
             session has not been shown"
        ),
        "{text}"
    );
    let ssh = text
        .lines()
        .find(|l| l.starts_with("- `bash` `ls -l ~/.ssh/headless_server"))
        .expect("the denied ssh call");
    assert!(
        ssh.contains("denied: `~/.ssh/headless_server` is in the .ssh store"),
        "{ssh}"
    );
    assert!(
        text.contains(
            "cargo fmt -p letibot-room -p letibot-harnessd 2>&1 | tail -5; git status --short`: \
             `j48` was killed at its memory cap (peak 64 MiB of a 64 MiB cap); the harness said: \
             Run it again with memory: \"2G\""
        ),
        "the inline kill is a failed call, with its cap and the retry named: {text}"
    );
    assert!(
        SessionFacts::of(&fixture(), Some(ROOT))
            .unexplained_denials()
            .is_empty()
    );
}

#[test]
fn the_fixture_yields_the_six_changed_paths() {
    let text = rendered();
    let files: Vec<&str> = text
        .split("### Files changed, newest first\n")
        .nth(1)
        .expect("a files list")
        .lines()
        .take_while(|l| l.starts_with("- "))
        .collect();
    let mut paths: Vec<&str> = files
        .iter()
        .map(|l| l.trim_start_matches("- ").trim_matches('`'))
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "crates/harnessd/src/room/peering.rs",
            "crates/room/src/peer/frame.rs",
            "crates/room/src/peer/mod.rs",
            "crates/room/src/peer/profile.rs",
            "crates/room/src/server.rs",
            "crates/room/tests/peering.rs",
        ]
    );
}

fn base_note(facts: &str) -> TranscriptItem {
    TranscriptItem::System {
        text: format!(
            "Earlier conversation is replaced by this summary.\n\n## Objective\n- x\n\n{facts}\n\n\
             ## What was evicted before this record was written\n\n- u1 `read` a.rs: big; 9 bytes"
        ),
        origin: SystemOrigin::Update,
    }
}

fn bash(id: &str, command: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": command }).to_string(),
        }],
        truncated: false,
    }
}

fn ok(id: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: "bash".into(),
        outcome: ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

fn job_notice(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        parts: vec![UserPart::Text { text: text.into() }],
        speaker: Speaker::Agent,
    }
}

/// A second fold reads the first fold's section back and keeps every row of it.
#[test]
fn a_second_fold_carries_the_first_folds_rows() {
    let first = rendered();
    let items = vec![
        base_note(&first),
        bash("c1", "git commit -am 'more' && git log --oneline -1"),
        ok(
            "c1",
            "[pk/62715545/peer-seat-facts 71959ebe4] more\n 1 file changed, 2 insertions(+)",
        ),
        job_notice(
            "[job] a job you backgrounded has ended:\n  - `rcheck-bridge-lab1x2 · j58` exited 0 \
             after 15m44s\nOutput: `job_output` job=\"j58\".",
        ),
    ];
    let second = SessionFacts::of(&items, Some(ROOT));
    assert_eq!(
        second.branch.as_deref(),
        Some("pk/62715545/peer-seat-facts")
    );
    let text = second.render(FACTS_CAP_CHARS);
    for needle in [
        "`cc08f0983`",
        "`71959ebe4` more - 1 file changed, 2 insertions(+)",
        "- `j51` rcheck-room-lab1x1: signalled 9",
        "- `j53`",
        "- `j58` rcheck-bridge-lab1x2: exited 0",
        "crates/harnessd/src/room/peering.rs",
        "`f376fb35a`",
    ] {
        assert!(text.contains(needle), "{needle} lost:\n{text}");
    }
    let commits = text.split("### Commits, newest first\n").nth(1).unwrap();
    assert!(
        commits.starts_with("- `71959ebe4`"),
        "newest first: {commits}"
    );
    // A third fold over the second's section alone is the same section.
    let third = SessionFacts::of(&[base_note(&text)], Some(ROOT)).render(FACTS_CAP_CHARS);
    assert_eq!(third, text);
}

/// A record that copied the heading does not replace the harness's own section below it.
#[test]
fn the_harness_section_wins_over_a_copied_heading() {
    let text = format!(
        "{FACTS_HEADER}\n- branch: `pk/26061298/peer-seat-facts`\n\n## Next Move\n\n{}",
        rendered()
    );
    let f = SessionFacts::carried(&text).unwrap();
    assert_eq!(f.branch.as_deref(), Some("pk/62715545/peer-seat-facts"));
}

/// 400 jobs and 400 commits fit the cap, newest first, and the cut is said per list.
#[test]
fn four_hundred_jobs_and_commits_render_within_the_cap() {
    let mut items = Vec::new();
    for i in 0..400u32 {
        let id = format!("c{i}");
        items.push(bash(&id, "git commit -qam x && git log --oneline -1"));
        items.push(ok(
            &id,
            &format!(
                "{:09x} commit number {i}\n 3 files changed, {i} insertions(+)",
                0xa000_0000u64 + u64::from(i)
            ),
        ));
        items.push(job_notice(&format!(
            "[job] a job you backgrounded has ended:\n  - `check-{i} · j{i}` exited 0 after 1s\n"
        )));
    }
    let text = SessionFacts::of(&items, None).render(FACTS_CAP_CHARS);
    assert!(text.len() <= FACTS_CAP_CHARS, "{} chars", text.len());
    assert!(text.contains("- `j399` check-399: exited 0"), "{text}");
    assert!(text.contains("commit number 399"), "{text}");
    assert!(!text.contains("- `j0` "), "the oldest job is cut");
    let said: Vec<&str> = text
        .lines()
        .filter(|l| l.ends_with(" older rows not shown"))
        .collect();
    assert_eq!(said.len(), 2, "{said:?}");
    // The cut survives the next fold, added to whatever that fold cuts.
    let again = SessionFacts::of(&[base_note(&text)], None);
    let back = again.render(FACTS_CAP_CHARS);
    assert_eq!(back, text);
}

#[test]
fn a_denial_without_its_reason_is_filled_from_the_store() {
    let items = vec![
        bash("d1", "ssh lab1x1 uptime"),
        TranscriptItem::ToolResult {
            call_id: "d1".into(),
            name: "bash".into(),
            outcome: ToolOutcome::Denied {
                req_id: "adj-1".into(),
            },
            payload: "[evicted]".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    ];
    let mut f = SessionFacts::of(&items, None);
    assert_eq!(f.unexplained_denials(), ["adj-1".to_string()]);
    f.explain_denial("adj-1", "the network is off this box\nmore");
    let text = f.render(FACTS_CAP_CHARS);
    assert!(
        text.contains("- `bash` `ssh lab1x1 uptime`: denied: the network is off this box"),
        "{text}"
    );
}

#[test]
fn a_session_with_nothing_exact_renders_nothing() {
    let items = vec![bash("a", "ls"), ok("a", "a.rs")];
    assert_eq!(
        SessionFacts::of(&items, Some(ROOT)).render(FACTS_CAP_CHARS),
        ""
    );
}
