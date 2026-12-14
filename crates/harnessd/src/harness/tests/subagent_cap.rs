//! `/subagents` at the session's door: the row the verb writes, the author it refuses by name, and
//! the number that comes back with the session. The allowance's own behaviour - the queue, the
//! lowering - is `childcap`'s; this is the seam between the line and the store.

use super::*;
use crate::nag_pause::NagBy;
use crate::slash::CapWant;

/// The verb moves a SESSION's cap, not the project's: the session's row carries it, a reopen of the
/// session reads it back onto a tree of its own, and a second session with no row keeps the config's
/// number.
#[test]
fn the_subagents_verb_moves_this_sessions_cap_and_the_row_keeps_it() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("subagent-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let session = |id: &str| {
        let mut cfg = Config::for_this_box(&dir);
        at_always_ask(&mut cfg);
        cfg.session_id = id.into();
        cfg.store = Some(db.clone());
        cfg
    };
    let configured = session("s-parent").leticode.child_limits().per_tree;
    let slots: crate::harness::children::TaskSlots = Default::default();
    let base = session("s-parent");
    let mut parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    parts.tree_slots = Some(slots.clone());
    let mut h = Harness::open_with_registry(
        &parts,
        base,
        Hub::new("s-parent"),
        None,
        None,
        letibot_sessionlog::registry::Registry::new(),
    )
    .expect("the session opens");

    assert_eq!(
        h.cap_row().value,
        configured.to_string(),
        "the config's number is in force at first"
    );
    assert!(
        !h.cap_row().source.contains("/subagents"),
        "and the row says where that number came from: {}",
        h.cap_row().source
    );

    // A session may not lift the thing that limits it, and the refusal says who asked.
    let refused = h.subagents_cap_verb(CapWant::Set(configured + 4), NagBy::Model);
    assert!(!refused.ok, "{:?}", refused.lines);
    let said = refused.lines.join(" ");
    assert!(
        said.contains("model"),
        "the refusal names its author: {said}"
    );
    assert_eq!(
        h.cap_row().value,
        configured.to_string(),
        "and nothing moved"
    );

    let reply = h.subagents_cap_verb(CapWant::Set(3), NagBy::Operator);
    assert!(reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(
        said.contains("daemon_max_running"),
        "the answer says the one cap it did NOT move: {said}"
    );
    assert_eq!(h.cap_row().value, "3", "the row the head draws");
    assert_eq!(h.cap_row().source, "this session's `/subagents`");
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert_eq!(
        store.subagent_cap("s-parent").unwrap(),
        Some(3),
        "and the store row a restart reads"
    );

    // The bare verb reports and writes nothing.
    let report = h.subagents_cap_verb(CapWant::Report, NagBy::Operator);
    assert!(report.ok, "{:?}", report.lines);
    assert!(
        report.lines.join(" ").contains("of 3"),
        "the report quotes the number in force: {:?}",
        report.lines
    );

    // `/subagents default` clears both halves.
    let reply = h.subagents_cap_verb(CapWant::Default, NagBy::Operator);
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(h.cap_row().value, configured.to_string());
    assert_eq!(store.subagent_cap("s-parent").unwrap(), None);

    // And a restart: the session opened again, on a tree of its own, with the same store.
    h.subagents_cap_verb(CapWant::Set(3), NagBy::Operator);
    drop(h);
    let base = session("s-parent");
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let h2 = Harness::open_with_registry(
        &parts,
        base,
        Hub::new("s-parent"),
        None,
        None,
        letibot_sessionlog::registry::Registry::new(),
    )
    .expect("the session opens again");
    assert_eq!(
        h2.cap_row().value,
        "3",
        "the cap came back with the session's row"
    );
    assert_eq!(h2.cap_row().source, "this session's `/subagents`");

    // A session with no row of its own is not touched by another session's cap.
    let base = session("s-other");
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let h3 = Harness::open_with_registry(
        &parts,
        base,
        Hub::new("s-other"),
        None,
        None,
        letibot_sessionlog::registry::Registry::new(),
    )
    .expect("the second session opens");
    assert_eq!(h3.cap_row().value, configured.to_string());
    assert!(
        !h3.cap_row().source.contains("/subagents"),
        "{}",
        h3.cap_row().source
    );
    assert_eq!(store.subagent_cap("s-other").unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// R533 (from 3eda316eb): `/subagents` moves the whole TREE's number, so the row it keeps has to be
/// the tree's. Run from a CHILD it wrote the child's row and moved the tree's cap - so the root's row
/// said the old number, a restart read `open_tree(fresh, root_row)` and brought that back, and the
/// child's row then overrode it on the child's own reopen. One row, at the root, and the child's
/// stays empty.
#[test]
fn the_verb_run_from_a_child_writes_the_trees_row_and_not_the_childs() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("subagent-cap-child-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let base_of = |id: &str, parent: Option<&str>| {
        let mut cfg = Config::for_this_box(&dir);
        at_always_ask(&mut cfg);
        cfg.session_id = id.into();
        cfg.parent_session_id = parent.map(str::to_string);
        cfg.store = Some(db.clone());
        cfg
    };
    let slots: crate::harness::children::TaskSlots = Default::default();
    // The ROOT opens first and makes the tree, which is what a daemon's worker does.
    let root_cfg = base_of("s-parent", None);
    let mut root_parts = Parts::load(&root_cfg).expect("the byte vocabulary needs no file");
    root_parts.tree_slots = Some(slots.clone());
    let root = Harness::open_with_registry(
        &root_parts,
        root_cfg,
        Hub::new("s-parent"),
        None,
        None,
        letibot_sessionlog::registry::Registry::new(),
    )
    .expect("the root opens");

    // And a child joins that tree.
    let child_cfg = base_of("s-parent-sub-1", Some("s-parent"));
    let mut child_parts = Parts::load(&child_cfg).expect("the byte vocabulary needs no file");
    child_parts.tree_slots = Some(slots.clone());
    let mut child = Harness::open_with_registry(
        &child_parts,
        child_cfg,
        Hub::new("s-parent-sub-1"),
        None,
        None,
        letibot_sessionlog::registry::Registry::new(),
    )
    .expect("the child opens");

    let reply = child.subagents_cap_verb(CapWant::Set(2), NagBy::Operator);
    assert!(reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(
        said.contains("the tree's row"),
        "the answer says whose row keeps it: {said}"
    );
    assert_eq!(
        child.cap_row().value,
        "2",
        "the number in force moved for the tree"
    );
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert_eq!(
        store.subagent_cap("s-parent").unwrap(),
        Some(2),
        "the row a restart reads is the ROOT's"
    );
    assert_eq!(
        store.subagent_cap("s-parent-sub-1").unwrap(),
        None,
        "and the child was given no row of its own to fight it with"
    );

    // A restart: the root reopens on a tree of its own and reads that row back.
    drop(child);
    drop(root);
    let root_cfg = base_of("s-parent", None);
    let root_parts = Parts::load(&root_cfg).expect("the byte vocabulary needs no file");
    let root = Harness::open_with_registry(
        &root_parts,
        root_cfg,
        Hub::new("s-parent"),
        None,
        None,
        letibot_sessionlog::registry::Registry::new(),
    )
    .expect("the root opens again");
    assert_eq!(
        root.cap_row().value,
        "2",
        "the cap came back with the tree's row"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
