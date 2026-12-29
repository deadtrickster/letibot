//! A session's recorded point, read at open: the operator's `/mode` on a resumed session wins over
//! a `--mode` in the command line, and a row this build cannot read is SAID rather than skipped.

use super::*;
use letibot_tools::adjudicate::{AdjudicationDecision, AdjudicationRequest, Adjudicator};
use letibot_tools::mode::Mode;

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A decider for a root session's open: a root may seat a gated tool, and a gate with nobody behind it
/// refuses to open a session at all. This one answers `deny` and is never asked by these tests.
struct Person;

impl Adjudicator for Person {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        let id = if req.options.iter().any(|o| o.id == "deny") {
            "deny"
        } else {
            "reject_once"
        };
        AdjudicationDecision::selected(req, id, "human:op", "no")
    }

    fn describe(&self) -> String {
        "asked at the head: a test".into()
    }
}

/// A root session opened over a store whose `session_mode` rows the test wrote first, with `at`
/// standing where a `--mode` on the command line would put it.
fn opened_at(dir: &Scratch, id: &str, at: Mode) -> Harness {
    let path = dir.0.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path);
    cfg.session_id = id.into();
    cfg.mode = at;
    cfg.vocab_gguf = None;
    // A `coder` on a Mac cannot be confined, and the boundary is not what this test is about.
    cfg.seat = crate::config::Seat::Coder;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    // The box's own search key and permission file are the operator's, not this fixture's.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    let parts = Parts::load(&cfg).expect("the tokeniser loads");
    Harness::open_with(&parts, cfg, Hub::new(id), Some(Box::new(Person)), None)
        .expect("the session opens")
}

/// The row `/mode allow-all` leaves: the point under its one storable name, and the operator's
/// word beside it.
fn record_allow_all(dir: &Scratch, id: &str, when: &str) {
    let path = dir.0.join("sessions.db");
    let rows = crate::modes::ModeStore::load(&path);
    rows.set_session(id, Mode::ALLOW_ALL_HERE, Some(when))
        .expect("the session's own row");
}

#[test]
fn a_recorded_allow_all_beats_the_mode_the_command_line_asked_for() {
    let dir = Scratch::new("point-on-open-recorded");
    let when = "2026-12-12T18:45:54Z";
    record_allow_all(&dir, "s-planner", when);
    // The daemon's line says `--mode writes-allowed`, which is what the operator typed when the
    // session was CREATED. On a resume the recorded decision is the one that holds.
    let h = opened_at(&dir, "s-planner", Mode::WRITES_ALLOWED);
    assert!(
        h.config().mode.name.starts_with("allow-all"),
        "the recorded point is the one this session opens at, not the command line's: {}",
        h.config().mode.name
    );
    let notes = h.open_notes().join("\n");
    assert!(
        notes.contains("because you said so on") && notes.contains(when),
        "the consent is disclosed, with the instant it was given: {notes}"
    );
    assert!(
        notes.contains("allow-all"),
        "and the point is named: {notes}"
    );
}

/// The whole cycle the 24 h bound cost a monitor package on 2026-12-29: the operator put the
/// session at `allow-all` and gave their word, its daemon ended, and a NEW daemon opened it with
/// the `--mode writes-allowed` every reopen is given. The point comes back with the session, and
/// so does what that point means to the engine running it - a Claude Code session at a consented
/// allow-all runs `auto`, and one that lost it runs `acceptEdits`.
#[test]
fn a_reopened_session_keeps_the_allow_all_it_was_consent_to() {
    let dir = Scratch::new("point-on-open-reopen");
    // 1. A new session, at the point its command line asked for.
    let h = opened_at(&dir, "s-monitor", Mode::WRITES_ALLOWED);
    assert_eq!(h.config().mode.name, Mode::WRITES_ALLOWED.name);
    assert_eq!(
        h.config().claude_permission_mode(),
        "acceptEdits",
        "what the engine runs at while the session is at writes allowed"
    );
    // 2. The operator moves it, with their word: the writer `move_and_record_at` uses, and no
    //    project row - a seat's `leticode_mode` speaks for one session.
    crate::modes::record(&h.mode_store, None, "s-monitor", Mode::ALLOW_ALL, true)
        .expect("the move is recorded");
    // 3. That daemon ends. Nothing is held across it: the next open reads only the rows.
    drop(h);
    // 4. A new daemon on the same store, with the argv `daemon_for_session` always passes.
    let again = opened_at(&dir, "s-monitor", Mode::WRITES_ALLOWED);
    assert_eq!(
        again.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the reopen opened it at the command line's point, not the one it was consented to"
    );
    assert_eq!(
        again.config().claude_permission_mode(),
        "auto",
        "and the engine it runs were not put back at the point the consent implies"
    );
    let notes = again.open_notes().join("\n");
    assert!(
        notes.contains("because you said so on"),
        "the consent that brought it back is disclosed: {notes}"
    );
    assert!(
        !again.mode_source().contains("fallen back"),
        "the recorded point was carried here, not dropped for want of a prerequisite: {}",
        again.mode_source()
    );
    // And the row is still the session's own with its word beside it, so a second reopen works
    // for the same reason as the first.
    let rows = crate::modes::ModeStore::load(&dir.0.join("sessions.db"));
    let (name, when) = rows
        .session_row("s-monitor")
        .0
        .map(|(m, when, _set_at)| (m, when))
        .expect("the session's own row survives its own open");
    assert_eq!(name.name, Mode::ALLOW_ALL.name);
    assert!(
        when.is_some(),
        "and so does the instant it was consented at"
    );
}

#[test]
fn the_command_lines_mode_is_what_a_new_session_opens_at() {
    let dir = Scratch::new("point-on-open-new");
    // No `session_mode` row: nobody has said anything about this session, so the line does.
    let h = opened_at(&dir, "s-fresh", Mode::WRITES_ALLOWED);
    assert_eq!(h.config().mode.name, Mode::WRITES_ALLOWED.name);
    let notes = h.open_notes().join("\n");
    assert!(
        !notes.contains("because you said so on"),
        "a session with nothing recorded has no consent to disclose: {notes}"
    );
}

#[test]
fn a_recorded_point_this_build_cannot_read_is_said_rather_than_skipped() {
    let dir = Scratch::new("point-on-open-unreadable");
    let path = dir.0.join("sessions.db");
    // A row a NEWER build wrote, or one a person edited: this build has no such point, and the
    // session's decision is not the same thing as no decision.
    Store::open(&path)
        .expect("the store")
        .set_session_mode("s-stale", "hyperdrive", None)
        .expect("a row this build cannot parse");
    let h = opened_at(&dir, "s-stale", Mode::WRITES_ALLOWED);
    let notes = h.open_notes().join("\n");
    assert!(
        notes.contains("recorded point could not be read") && notes.contains("hyperdrive"),
        "the row is said, by name: {notes}"
    );
    assert_eq!(
        h.config().mode.name,
        Mode::WRITES_ALLOWED.name,
        "and the session opens where it was started, since nothing readable says otherwise"
    );
}
