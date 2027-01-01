//! The alarm on the edge says what went wrong in a person's words, and it is a CONDITION: the
//! endpoint answering, or the daemon's own list no longer carrying the notice, takes it down.

use super::*;

/// The edge names the fault's own sentence's first clause, not the code the log is grepped with.
#[test]
fn the_edge_names_a_fault_in_plain_words() {
    for (code, detail, said) in [
        (
            "model_endpoint_retry",
            "the endpoint refused the connection (ECONNREFUSED) — the ladder is spent",
            "failed: the endpoint refused the connection · /status",
        ),
        (
            "gh_token_absent",
            "this seat carries no `GITHUB_TOKEN`: run `gh auth login`",
            "failed: this seat carries no GITHUB_TOKEN · /status",
        ),
        (
            "catalogue_refresh_failed",
            "permission denied writing ~/.cache/letibot/models.json",
            "failed: permission denied writing ~/.cache/letibot/models.json · /status",
        ),
    ] {
        let mut a = app();
        a.session_id = "s1".into();
        a.apply(ServerFrame::Event(env(
            1,
            SessionEvent::Warning {
                code: code.into(),
                detail: detail.into(),
                compaction: None,
            },
        )));
        assert_eq!(a.alarm_word().as_deref(), Some(said), "{code}");
        // 80 columns cut the pointer to `/status` before they cut the fault.
        let fault = said.trim_end_matches(" · /status");
        let narrow = a.screen(80, 24).join("\n");
        assert!(narrow.contains(fault), "{code}: at 80 columns:\n{narrow}");
        let screen = a.screen(120, 24).join("\n");
        assert!(
            screen.contains("⚠ failed: ") && screen.contains(&said["failed: ".len()..]),
            "{code}: the edge does not carry the fault's words:\n{screen}"
        );
        assert!(
            !screen.contains(code),
            "{code}: the edge spells the internal code:\n{screen}"
        );
    }
}

/// A turn the model answered proves the endpoint answers: its fault is spent and the edge goes
/// down with it, while `/notes` still holds the sentence as history.
#[test]
fn an_answer_ends_the_endpoints_fault() {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Warning {
            code: "model_endpoint_retry".into(),
            detail: "the endpoint refused the connection (ECONNREFUSED)".into(),
            compaction: None,
        },
    )));
    assert_eq!(a.failed, 1, "the fault stands");
    a.apply(ServerFrame::Event(env(2, finished_costing("t1", None))));
    assert_eq!(a.failed, 0, "an answer ends the endpoint's fault");
    assert!(
        a.alarm_word().is_none(),
        "the edge still points at a fault that is over: {:?}",
        a.alarm_word()
    );
    let named = a.fault_codes(letibot_sessionlog::warning::Class::Failure);
    assert!(named.is_empty(), "/status still names the fault: {named:?}");
}

/// A fresh snapshot is the daemon's own list of what still stands: the notice it no longer carries
/// has ended, and the edge comes down.
#[test]
fn a_snapshot_without_the_notice_ends_the_fault() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Warning {
            code: "gh_token_absent".into(),
            detail: "this seat carries no `GITHUB_TOKEN`: run `gh auth login`".into(),
            compaction: None,
        },
    )));
    assert_eq!(a.failed, 1, "the seat opened without a token");
    // The daemon says the same session now opens WITH the token: its list carries no such notice.
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    assert_eq!(a.failed, 0, "a notice the daemon no longer carries is over");
    assert!(
        a.alarm_word().is_none(),
        "the edge still accuses a seat that carries the token: {:?}",
        a.alarm_word()
    );
}
