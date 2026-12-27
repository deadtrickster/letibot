//! A session on the Claude engine has one plan: Claude Code's `todo_write` goes to the bridge's
//! board, and the daemon's own board, which the plan check reads, follows the states it moves.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Engine;
use letibot_tokencore::store::TodoStatus;
use letibot_tools::mode::Mode;

fn turn(h: &mut Harness, words: &str) {
    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text { text: words.into() }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    h.claude_rounds().expect("the fake answers the turn");
}

/// A row planned before `/models claude` stays on the daemon's board, so a finish the board never
/// hears is asked about at every check.
#[test]
fn a_row_claude_code_marks_done_leaves_the_plan_check_silent() {
    let (own, _bin) = a_box_with_claude("claude-board");
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.session_id = "s-claude-board".into();
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    cfg.engine = Engine::Claude;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
    )
    .expect("the session opens");
    h.todos
        .upsert_model(&[("the planned row".into(), TodoStatus::InProgress, Vec::new())]);
    assert!(h.nag_notice().is_some(), "an open row is asked about");

    turn(&mut h, "FAKE-TODO-REFUSED");
    assert!(h.nag_notice().is_some(), "a refused write moved nothing");

    turn(&mut h, "FAKE-TODO-DONE");
    assert_eq!(h.nag_notice(), None);
    let store = letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("the store");
    assert_eq!(
        store.todos(&cfg.session_id).expect("the board")[0].status,
        TodoStatus::Completed,
        "a restart reads the row finished"
    );
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);
}
