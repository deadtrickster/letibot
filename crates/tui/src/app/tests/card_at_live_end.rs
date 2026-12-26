//! A card raised while the reader is scrolled back is shown with its turn: the view follows again.

use super::*;

fn permission(req: &str) -> SessionEvent {
    SessionEvent::DecisionRequested {
        write_targets: Vec::new(),
        edits: Vec::new(),
        req_id: req.into(),
        kind: "permission".into(),
        call_id: None,
        access: "write".into(),
        summary: "`edit` wants write access".into(),
        target: "README.md".into(),
        detail: String::new(),
        options: decision_with(&[
            letibot_sessionlog::event::OptionKind::AllowOnce,
            letibot_sessionlog::event::OptionKind::RejectOnce,
        ])
        .options,
        options_note: String::new(),
        choices: Vec::new(),
        because: String::new(),
        advice: None,
        subagent: None,
        shadow: None,
        deadline: None,
        on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
    }
}

fn scrolled_back(w: usize, h: usize) -> App {
    let mut a = app();
    for i in 0..60u64 {
        a.apply(ServerFrame::Event(env(
            i * 2 + 1,
            testing::appended(&format!("s.{i}"), "user"),
        )));
        a.apply(ServerFrame::Event(env(
            i * 2 + 2,
            testing::content(&format!("s.{i}"), &format!("message {i}\n")),
        )));
    }
    a.screen(w, h);
    for _ in 0..3 {
        a.key(Key::PageUp);
        a.screen(w, h);
    }
    assert!(!a.following(), "the premise: the view is held");
    a
}

#[test]
fn a_new_card_brings_the_view_to_the_live_end() {
    for (w, h) in [(80, 24), (120, 40), (200, 50)] {
        let mut a = scrolled_back(w, h);
        assert!(!a.screen(w, h).join("\n").contains("message 59"));
        a.apply(ServerFrame::Event(env(200, permission("d1"))));
        let shot = a.screen(w, h).join("\n");
        assert!(a.following(), "{w}x{h}: still held");
        assert!(shot.contains("message 59"), "{w}x{h}: {shot}");
        assert!(shot.contains("wants write access"), "{w}x{h}: {shot}");
        let trimmed: Vec<&str> = shot.lines().map(str::trim_end).collect();
        let at = trimmed
            .iter()
            .position(|r| r.contains("message 59"))
            .expect("the newest row");
        let tail = trimmed[at..].join("\n");
        assert_eq!(
            golden(&format!("card-live-end-{w}x{h}.txt"), tail.clone()),
            tail
        );
    }
}

#[test]
fn a_redelivered_card_does_not_move_a_held_view_again() {
    let mut a = app();
    for i in 0..60u64 {
        a.apply(ServerFrame::Event(env(
            i * 2 + 1,
            testing::appended(&format!("s.{i}"), "user"),
        )));
        a.apply(ServerFrame::Event(env(
            i * 2 + 2,
            testing::content(&format!("s.{i}"), &format!("message {i}\n")),
        )));
    }
    a.apply(ServerFrame::Event(env(200, permission("d1"))));
    a.screen(120, 40);
    for _ in 0..3 {
        a.key(Key::PageUp);
        a.screen(120, 40);
    }
    assert!(!a.following());
    a.apply(ServerFrame::Event(env(201, permission("d1"))));
    assert!(
        !a.following(),
        "a refresh of the same card moved the reader"
    );
}
