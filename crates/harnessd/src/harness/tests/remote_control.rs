//! `/remote-control` while a turn is running: the immediate-slash gate takes the verb, so it
//! must be answered there instead of consumed and dropped, and the row and settings mark move.

use super::*;
use crate::nag_pause::NagBy;
use crate::slash::{RemoteControlVerb, Slash};

fn a_session(tag: &str) -> (Harness, std::path::PathBuf, String) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("remote-control-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let id = format!("s-rc-{tag}");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.vocab_gguf = None;
    cfg.session_id = id.clone();
    cfg.store = Some(db.clone());
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let h = Harness::open(&parts, cfg, Hub::new(&id)).expect("the session opens");
    (h, db, id)
}

/// The busy-turn gate takes `/remote-control`, and `busy_slash_reply` answers it: the row says
/// on, the settings row says on (so a head draws its mark), and the answer is the verb's own.
#[test]
fn remote_control_is_answered_while_a_turn_runs() {
    let (mut h, db, id) = a_session("busy");
    let line = "remote-control on";
    assert!(
        Harness::handles_slash_while_busy(line),
        "the gate admits the verb, so the running turn is where it lands"
    );
    assert!(
        Harness::handles_slash_while_busy("remote-control status"),
        "and `status` with it"
    );
    let reply = h
        .busy_slash_reply(Slash::parse(line), line, NagBy::Operator)
        .expect("the busy path answers /remote-control; None means the line was dropped");
    assert!(reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(said.contains("remote-control: on"), "{said}");
    assert_eq!(
        h.remote_control_row().value,
        "on",
        "the settings row a head draws the mark from"
    );
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert!(
        store.remote_control(&id).unwrap_or(false),
        "the exposure is the session's own row"
    );

    // And a second line toggles it back while the turn is still running.
    let off = h
        .busy_slash_reply(
            Slash::parse("remote-control"),
            "remote-control",
            NagBy::Operator,
        )
        .expect("bare toggles");
    assert!(off.ok, "{:?}", off.lines);
    assert!(off.lines.join(" ").contains("remote-control: off"));
    assert_eq!(h.remote_control_row().value, "off");
}

/// A model or bridge line is refused by name, not written: exposure is the operator's grant.
#[test]
fn a_model_line_cannot_expose_the_session_while_a_turn_runs() {
    let (mut h, db, id) = a_session("model");
    let line = "remote-control on";
    let reply = h
        .busy_slash_reply(Slash::parse(line), line, NagBy::Model)
        .expect("the busy path still answers the refusal");
    assert!(!reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(said.contains("the operator's verb"), "{said}");
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert!(
        !store.remote_control(&id).unwrap_or(false),
        "nothing written"
    );
    assert_eq!(h.remote_control_row().value, "off");
}

/// `status` answers the state without moving it.
#[test]
fn status_reports_without_moving_the_row() {
    let (mut h, db, id) = a_session("status");
    let reply = h
        .busy_slash_reply(
            Slash::RemoteControl(RemoteControlVerb::Status),
            "remote-control status",
            NagBy::Operator,
        )
        .expect("status is answered");
    assert!(reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(said.contains("remote-control: off"), "{said}");
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert!(!store.remote_control(&id).unwrap_or(false));
}
