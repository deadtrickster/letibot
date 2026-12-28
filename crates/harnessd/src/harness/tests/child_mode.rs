//! A child's point only narrows: every door that moves it is held under the parent's live point,
//! and a parent that narrows narrows its children.

use super::*;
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

/// A child session at `at`, held under a parent cell at the same point. Built without a
/// vocabulary: the point a session may stand at does not depend on one, and a fixture that needs
/// a model on the box skips every test in this file wherever none is installed.
fn child_at(
    dir: &Scratch,
    id: &str,
    at: Mode,
) -> (Harness, Arc<std::sync::Mutex<Mode>>, std::path::PathBuf) {
    child_with(dir, id, at, |_| {})
}

/// [`child_at`], with the config touched before the open.
fn child_with(
    dir: &Scratch,
    id: &str,
    at: Mode,
    touch: impl FnOnce(&mut Config),
) -> (Harness, Arc<std::sync::Mutex<Mode>>, std::path::PathBuf) {
    let path = dir.0.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path.clone());
    cfg.session_id = id.into();
    cfg.parent_session_id = Some("s-parent".into());
    cfg.mode = at;
    // A search key on the box seats `web_search`, and a gated tool with nobody behind the gate
    // refuses the open.
    cfg.web_search = None;
    touch(&mut cfg);
    let parts = Parts::load(&cfg).expect("the tokeniser loads");
    // A gate that holds a point: `Harness::open` seats `NoBoundary` when nothing can be asked, and
    // that gate has no mode to move, so a test about which point a child may stand at cannot run.
    let mut h = Harness::open_with(
        &parts,
        cfg,
        Hub::new(id),
        Some(Box::new(letibot_tools::adjudicate::NoAdjudicator)),
        None,
    )
    .expect("the session opens");
    let parent = Arc::new(std::sync::Mutex::new(at));
    h.follow_parent(parent.clone());
    (h, parent, path)
}

fn warnings(hub: &Arc<Hub>, code: &str) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_child_cannot_widen_past_its_parent_by_mode_or_by_the_bridge() {
    let dir = Scratch::new("child-mode-widen");
    let (mut h, _parent, path) = child_at(&dir, "s-parent-sub-1", Mode::WRITES_ALLOWED);
    assert_eq!(h.parent_mode(), Some(Mode::WRITES_ALLOWED));

    // `/mode`, taken by the session's own turn.
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    h.hub.submit(
        &head.head_id,
        "m1",
        0,
        letibot_sessionlog::hub::CommandKind::Mode {
            name: "allow-all".into(),
            consented: true,
        },
    );
    h.apply_queued_mode();
    assert_eq!(
        h.config().mode,
        Mode::WRITES_ALLOWED,
        "the child stayed put"
    );
    let refused = warnings(&h.hub, "mode_set_refused");
    assert!(
        refused
            .iter()
            .any(|w| w.contains("wider than this session's parent")
                && w.contains(&format!("`{}`", Mode::WRITES_ALLOWED.name))),
        "the refusal names the parent's point: {refused:?}"
    );
    let rows = crate::modes::ModeStore::load(&path);
    // REVERSED on purpose. This asserted that the session had NO row after the refusal, on the
    // doctrine that a point a child did not choose is not its own record. The operator's rule is the
    // other one: a child's effective point IS recorded at its open, with `point_from` saying it was
    // handed down, so the store can answer what a child ran at. *Nothing moved* is the assertion
    // that keeps this test's meaning, and it is now read off the row's POINT: a refused move leaves
    // the row exactly as the open wrote it.
    assert_eq!(
        rows.session("s-parent-sub-1").map(|(m, _)| m),
        Some(Mode::WRITES_ALLOWED),
        "a refused move did not change the point the child opened at"
    );
    assert_eq!(
        rows.point_from("s-parent-sub-1").as_deref(),
        Some(crate::modes::POINT_INHERITED),
        "and it is still the record of what it was handed, not a choice"
    );
    assert_ne!(
        rows.for_project(h.workspace()).name,
        Mode::ALLOW_ALL.name,
        "and no project row"
    );

    // `leticode_mode`, which the bridge sends as a confirmation request.
    let e = h
        .ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
        .expect_err("the bridge's door is refused too");
    assert!(e.contains("wider than this session's parent"), "{e}");
    assert_eq!(h.config().mode, Mode::WRITES_ALLOWED);

    // The direct door, and narrowing, which is always allowed.
    assert!(h.set_mode(Mode::ALLOW_ALL).is_err());
    h.set_mode(Mode::READ_ONLY).expect("a child may narrow");
    h.set_mode(Mode::WRITES_ALLOWED)
        .expect("and come back up to its parent's point");
}

/// A grandchild's ceiling is its parents' POINTS, and a row marked `inherited` is a COPY of one - not
/// a word of its own. Read as a ceiling it freezes a widened ancestor out of its own descendants:
/// after a root moved to `allow-all` and the daemon restarted, a grandchild came back at the child's
/// stale copy - one level down from the symptom the open's own row guard already fixed.
#[test]
fn a_grandchild_comes_back_at_the_point_its_root_widened_to() {
    let dir = Scratch::new("child-mode-grandchild");
    let store = crate::modes::ModeStore::load(&dir.0.join("sessions.db"));
    // The rows a restart reads: the root's own consented word, and the child's copy of where it
    // stood when it opened.
    store
        .set_session("s-root", Mode::ALLOW_ALL_HERE, Some("2026-12-12T00:00:00Z"))
        .expect("the root's row");
    // The tree, from the registry: the parent edge is what makes a ceiling findable at all.
    let registry = letibot_sessionlog::Registry::new();
    for (id, parent) in [("s-root", None), ("s-c", Some("s-root"))] {
        registry
            .adopt(
                Hub::new(id),
                "",
                letibot_sessionlog::SessionWiring {
                    workspace: dir.0.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                parent.map(str::to_string),
            )
            .expect("the tree is a fact of the registry");
    }
    let ceiling = |from: &str| {
        store
            .record_inherited("s-c", Mode::WRITES_ALLOWED, None, from)
            .expect("the child's row");
        super::super::open::stored_point(&store, &registry, "s-c", Mode::ALWAYS_ASK, &dir.0).name
    };
    assert_eq!(
        ceiling(crate::modes::POINT_INHERITED),
        Mode::ALLOW_ALL_HERE.name,
        "the child's copy is not a ceiling: the root widened after it, and the grandchild comes \
         back where the root stands"
    );
    assert_eq!(
        ceiling(crate::modes::POINT_INHERITED_CLAMPED),
        Mode::ALLOW_ALL_HERE.name,
        "nor is a copy the child's own SEAT could not carry: a clamp is not a person's word"
    );
    // And a word that IS the child's own still narrows its descendants: what the fix skips is a
    // copy, not a decision.
    store
        .set_session("s-c", Mode::WRITES_ALLOWED, None)
        .expect("the child's own word");
    assert_eq!(
        super::super::open::stored_point(&store, &registry, "s-c", Mode::ALWAYS_ASK, &dir.0).name,
        Mode::WRITES_ALLOWED.name,
        "a parent that narrowed ITSELF still narrows its children"
    );
}

/// A session a Claude Code seat started has nobody's mode above it, so its row is its own word for
/// its children too, wider than the daemon's default or not, whatever mark an open left on it.
#[test]
fn a_seats_session_hands_its_children_the_mode_on_its_row() {
    let dir = Scratch::new("child-mode-seat");
    let store = crate::modes::ModeStore::load(&dir.0.join("sessions.db"));
    let registry = letibot_sessionlog::Registry::new();
    registry
        .adopt(
            Hub::new("s-seated"),
            "",
            letibot_sessionlog::SessionWiring {
                workspace: dir.0.to_string_lossy().into_owned(),
                ..Default::default()
            },
            Some("cc-starter".into()),
        )
        .expect("the registry takes it");
    let handed = || {
        super::super::open::stored_point(
            &store,
            &registry,
            "s-seated",
            Mode::WRITES_ALLOWED,
            &dir.0,
        )
        .name
    };
    let when = Some("2026-12-12T00:00:00Z");
    store
        .set_session("s-seated", Mode::ALLOW_ALL_HERE, when)
        .expect("the row");
    assert_eq!(handed(), Mode::ALLOW_ALL_HERE.name);
    store
        .record_inherited(
            "s-seated",
            Mode::ALLOW_ALL_HERE,
            when,
            crate::modes::POINT_INHERITED,
        )
        .expect("the row");
    assert_eq!(handed(), Mode::ALLOW_ALL_HERE.name);
}

#[test]
fn a_parent_that_narrows_narrows_its_child() {
    let dir = Scratch::new("child-mode-narrow");
    let (mut h, parent, _path) = child_at(&dir, "s-parent-sub-2", Mode::WRITES_ALLOWED);
    *parent.lock().unwrap() = Mode::READ_ONLY;
    h.follow_its_parent();
    assert!(
        h.config().mode.no_wider_than(Mode::READ_ONLY),
        "the child follows its parent down, at {}",
        h.config().mode.name
    );
    let said = warnings(&h.hub, "mode_set");
    assert!(
        said.iter()
            .any(|w| w.contains(&format!("the parent moved to `{}`", Mode::READ_ONLY.name))),
        "the child says why it moved: {said:?}"
    );
    // And it cannot go back up past the parent.
    assert!(h.set_mode(Mode::WRITES_ALLOWED).is_err());
}

#[test]
fn child_cannot_move_human_to_model_decider() {
    let dir = Scratch::new("child-mode-decider");
    let (mut h, _parent, _path) = child_with(&dir, "s-parent-sub-3", Mode::WRITES_ALLOWED, |cfg| {
        cfg.oracle = Some(letibot_turn::Endpoint::parse("127.0.0.1:9").unwrap());
    });
    let e = h
        .set_mode_consented(Mode::AUTO_EDITS, false)
        .expect_err("a person answers the parent's asks, so the child's may not go to a model");
    assert!(e.contains("wider than this session's parent"), "{e}");
    assert!(h.set_mode(Mode::AUTO).is_err());
    assert!(
        h.ask_mode_confirm("automode-edits", "head-bridge", "bridge", "r1", "")
            .is_err(),
        "nor through the bridge's door"
    );
    assert!(
        h.set_supervision(true).is_err(),
        "nor by turning the guard on"
    );
    assert_eq!(h.config().mode, Mode::WRITES_ALLOWED);
    assert!(!h.supervising());
}

/// A daemon's `Sessions` at `base`, holding one unrelated root, with the store at `path`.
fn daemon_at(
    dir: &Scratch,
    base: Mode,
) -> (
    Parts,
    Config,
    Arc<letibot_sessionlog::registry::Registry>,
    std::path::PathBuf,
) {
    let path = dir.0.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path.clone());
    cfg.session_id = "s-first".into();
    cfg.mode = base;
    // A gated tool seats the point the gate holds, and no tool here needs a key from the box: a
    // fixture that asked for `web_search` needed a Brave key, so a box without one could not run
    // this file at all.
    cfg.web_search = None;
    let parts = Parts::load(&cfg).expect("the tokeniser loads");
    let registry = letibot_sessionlog::registry::Registry::new();
    for (id, parent) in [
        ("s-first", None),
        ("s-root", None),
        ("s-root-sub-1", Some("s-root".to_string())),
    ] {
        registry
            .create_under(
                id,
                "",
                letibot_sessionlog::registry::SessionWiring {
                    model: cfg.model.clone(),
                    dialect: "qwen".into(),
                    endpoint: "127.0.0.1:1".into(),
                    workspace: cfg.workspace.display().to_string(),
                },
                parent,
            )
            .expect("the entry a door makes");
    }
    (parts, cfg, registry, path)
}

/// After a restart the parent is not open, and the child is reopened by a door that is not
/// the spawn. It comes back at its own narrowed row, held under its parent's stored point.
#[test]
fn a_reopened_child_keeps_its_narrowed_point_and_ceiling() {
    let dir = Scratch::new("child-mode-reopen");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    let rows = crate::modes::ModeStore::load(&path);
    rows.set_session("s-root", Mode::READ_ONLY, None).unwrap();
    rows.set_session("s-root-sub-1", Mode::READ_ONLY, None)
        .unwrap();
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");
    sessions.open("s-root-sub-1").expect("the child reopens");
    let h = sessions.held("s-root-sub-1").expect("held");
    assert_eq!(
        h.config().mode,
        Mode::READ_ONLY,
        "its own row, not the base"
    );
    assert_eq!(h.parent_mode(), Some(Mode::READ_ONLY), "the parent's row");
    let e = h
        .set_mode(Mode::WRITES_ALLOWED)
        .expect_err("the ceiling is the parent's point");
    assert!(e.contains("wider than this session's parent"), "{e}");
}

/// A child reopened while its parent was closed follows the parent once it opens and narrows.
#[test]
fn a_reopened_child_follows_its_parent_once_the_parent_opens() {
    let dir = Scratch::new("child-mode-follow");
    let (parts, cfg, registry, _path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");
    sessions.open("s-root-sub-1").expect("the child reopens");
    assert_eq!(
        sessions.held("s-root-sub-1").unwrap().config().mode,
        Mode::WRITES_ALLOWED
    );
    sessions.open("s-root").expect("the parent opens");
    sessions
        .held("s-root")
        .unwrap()
        .set_mode(Mode::READ_ONLY)
        .expect("a root narrows");
    let h = sessions.held("s-root-sub-1").unwrap();
    h.follow_its_parent();
    assert!(
        h.config().mode.no_wider_than(Mode::READ_ONLY),
        "the child follows the live parent down, at {}",
        h.config().mode.name
    );
}

/// A child that cannot be moved to the point its parent narrowed to may not run where it is: it
/// is held at `read-only`, so the next write is refused rather than run at the wider point with a
/// warning on the log and nothing else.
#[test]
fn a_failed_narrowing_refuses_the_next_call() {
    let dir = Scratch::new("child-mode-floor");
    let (mut h, _, _) = child_at(&dir, "s-parent-sub-2", Mode::WRITES_ALLOWED);
    assert_eq!(h.config().mode, Mode::WRITES_ALLOWED);

    h.hold_at_floor(
        "the parent moved to `read-only` and this session could not follow: test fixture".into(),
    );
    assert_eq!(
        h.config().mode,
        Mode::READ_ONLY,
        "a child that cannot follow is not left at the wider point"
    );

    assert!(
        !h.config().mode.seats(letibot_tools::schema::Access::Write),
        "the point a failed narrowing leaves refuses every write: the gate's seat arm is what \
         makes that a refusal, and `a_point_that_does_not_seat_an_access_refuses_it` is its test"
    );
    let held = warnings(&h.hub, "mode_set_refused");
    assert!(
        held.iter().any(|w| w.contains("held at `read-only`")),
        "the log says it is held rather than only that it could not follow: {held:?}"
    );
}

/// A fork of a child is a child of the same parent, and it keeps the point it was forked at: a
/// continuation may not open wider than the session it continues, and a fork that opened as a
/// root would sit at the project's row instead of under the ceiling.
#[test]
fn a_fork_of_a_child_keeps_its_parent_and_ceiling() {
    let dir = Scratch::new("child-mode-fork");
    let (mut h, _parent, path) = child_at(&dir, "s-parent-sub-9", Mode::WRITES_ALLOWED);
    let (id, _transcript) = h
        .fork_into_new_session(0)
        .expect("the fork is written to the store");

    let store = letibot_tokencore::Store::open(&path).expect("the store opens");
    let row = store.session(&id).expect("the row reads").expect("a row");
    assert_eq!(
        row.parent_session_id.as_deref(),
        Some("s-parent"),
        "the fork opened as a root, so it sits at the project's row and not under its parent"
    );
    assert_eq!(
        store.session_origin(&id).unwrap().as_deref(),
        Some("operator"),
        "the origin travels with the conversation"
    );
    let modes = crate::modes::ModeStore::open(Some(&path));
    assert_eq!(
        modes.session(&id).map(|(m, _)| m),
        Some(Mode::WRITES_ALLOWED),
        "the fork reopens at the point it was forked at"
    );
}

fn mode_command(name: &str, consented: bool) -> letibot_sessionlog::hub::QueuedCommand {
    letibot_sessionlog::hub::QueuedCommand {
        head_id: "head-1".into(),
        identity: "dead".into(),
        client_request_id: "m1".into(),
        at_seq: 0,
        enqueued_ms: 0,
        kind: letibot_sessionlog::hub::CommandKind::Mode {
            name: name.into(),
            consented,
        },
    }
}

/// A `/mode` the session cannot carry writes no project row, and a row it cannot carry left by an
/// older daemon does not fail the next open in that project: it falls back and says so.
#[test]
fn mode_refused_move_writes_no_project_row_and_next_open_succeeds() {
    let dir = Scratch::new("mode-refused-row");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let ws = cfg.workspace.clone();
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");
    // No oracle on this daemon, so `automode` cannot be carried.
    sessions.dispatch("s-first", &mode_command("automode", false));
    assert_eq!(
        sessions.held("s-first").unwrap().config().mode,
        Mode::ALWAYS_ASK,
        "the session did not move"
    );
    let rows = crate::modes::ModeStore::load(&path);
    assert!(!rows.is_set(&ws), "no project row for a refused move");
    assert!(rows.session("s-first").is_none(), "nor a session row");

    let mut rows = crate::modes::ModeStore::load(&path);
    rows.set(&ws, Mode::AUTO).unwrap();
    sessions
        .open("s-root")
        .expect("an uncarryable row falls back rather than failing the open");
    let h = sessions.held("s-root").unwrap();
    assert!(h.config().mode.no_wider_than(Mode::AUTO));
    assert_ne!(h.config().mode, Mode::AUTO);
    assert!(
        h.open_notes()
            .iter()
            .any(|n| n.contains("cannot be carried here")),
        "{:?}",
        h.open_notes()
    );
}

fn session_row(path: &std::path::Path, id: &str) -> Option<&'static str> {
    crate::modes::ModeStore::load(path)
        .session(id)
        .map(|(m, _)| m.name)
}

/// The report's own shape: a seat moves a SUBAGENT's point. The narrowing is nobody's to confirm
/// and is applied on the child's own thread; a widening the parent's ceiling permits still belongs
/// to a person; and either way the row written is the child's. The project's standing point is a
/// head's `/mode` to set — a daemon holding a dozen package sessions in one checkout must not have
/// one of them move the point every later session opens on.
#[test]
fn a_seat_moves_a_childs_point_and_writes_the_childs_row_only() {
    let dir = Scratch::new("mode-child-session-row");
    let (mut h, parent, path) = child_at(&dir, "s-parent-sub-1", Mode::WRITES_ALLOWED);
    let ws = h.workspace().to_path_buf();

    // Narrowing: no card, no question, applied where it was asked.
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r1", "")
        .expect("a narrowing is applied, not asked about");
    assert_eq!(h.config().mode, Mode::READ_ONLY, "the child moved");
    assert!(
        warnings(&h.hub, "mode_set")
            .iter()
            .any(|w| w.contains(Mode::READ_ONLY.name)),
        "the move the seat made is legible afterwards: {:?}",
        warnings(&h.hub, "mode_set")
    );
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        rows.session("s-parent-sub-1").map(|(m, _)| m),
        Some(Mode::READ_ONLY),
        "the row written is the child's own"
    );
    assert!(
        !rows.is_set(&ws),
        "a seat's ask on ONE child wrote the project's standing point: {:?}",
        rows.for_project(&ws).name
    );

    // Widening, now that the parent stands where the child is asked to: still a person's answer.
    *parent.lock().unwrap_or_else(|e| e.into_inner()) = Mode::ALLOW_ALL;
    let head = h.hub.attach(
        "tui",
        "dead",
        letibot_sessionlog::protocol::Caps {
            can_decide: true,
            ..Default::default()
        },
        0,
    );
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r2", "")
        .expect("the child may stand where its parent does");
    assert_eq!(
        h.config().mode,
        Mode::READ_ONLY,
        "a widening lost the question that belongs to the operator: it moved before anybody \
         answered"
    );
    h.answer_mode_confirm("head-bridge:r2", true, &head.head_id, "dead")
        .expect("the yes lands on the confirmation this ask opened");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
    let rows = crate::modes::ModeStore::load(&path);
    // The row keeps the name that was ASKED for, with the consent beside it: the `allow-all (this
    // box, consented)` point in force is derived from that pair at the next open, the same way
    // `every_mode_door_writes_the_session_row` reads it for a root.
    let (m, when) = rows.session("s-parent-sub-1").expect("the child's row");
    assert_eq!(m.name, Mode::ALLOW_ALL.name, "the child's own row");
    assert!(when.is_some(), "with the answer beside it");
    assert!(
        !rows.is_set(&ws),
        "a person's YES to a seat's ask on a child is still not the project's record: {:?}",
        rows.for_project(&ws).name
    );
}

/// A card is answered by a PERSON, and neither list that puts it in front of a head says whose hand
/// typed: the socket hands every operator-role head the operator's signature, and `can_decide` is
/// declared on the client's own attach frame. So the ask goes to a person's head and no other: a
/// program's head is not on the card, and its attempt to answer is refused by the door that asks
/// which heads were asked. The card stays open for the person.
#[test]
fn only_a_persons_head_answers_a_mode_card() {
    let dir = Scratch::new("mode-card-person");
    let (mut h, parent, _path) = child_at(&dir, "s-parent-sub-1", Mode::WRITES_ALLOWED);
    *parent.lock().unwrap_or_else(|e| e.into_inner()) = Mode::ALLOW_ALL;
    let deciding = || letibot_sessionlog::protocol::Caps {
        can_decide: true,
        ..Default::default()
    };
    // Two heads that may decide: a program on a `remote` head - the bridge's own kind - and the
    // person's terminal.
    let seat = h.hub.attach("remote", "a-seat", deciding(), 0);
    let tui = h.hub.attach("tui", "dead", deciding(), 0);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
        .expect("the child may stand where its parent does");
    assert_eq!(
        h.config().mode,
        Mode::WRITES_ALLOWED,
        "the premise: a widening waits for an answer"
    );
    // The card went to the person and NOT to the program: the seat's head is not one of the heads
    // the ask was put in front of, and the door says exactly that rather than reading its answer.
    let why = h
        .answer_mode_confirm("head-bridge:r1", true, &seat.head_id, "a-seat")
        .expect_err("a program's head was never asked, so it cannot consent");
    assert!(
        why.contains("was not put in front of this head"),
        "the refusal says the card never reached the program: {why}"
    );
    assert!(
        !h.hub
            .deciding_heads_except_where("head-bridge", crate::waiting::a_persons_head)
            .contains(&seat.head_id),
        "the person's heads are the card's addressees, and a program's is not one of them"
    );
    assert_eq!(h.config().mode, Mode::WRITES_ALLOWED, "nothing moved");
    // The card is still open, and the same card takes the person's own yes.
    h.answer_mode_confirm("head-bridge:r1", true, &tui.head_id, "dead")
        .expect("the person's yes lands on the confirmation the ask opened");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
}

/// The bridge's `leticode_mode` goes through the ask door, and a point moved there is what a
/// restart brings back.
#[test]
fn ask_mode_confirm_persists_session_row() {
    let dir = Scratch::new("mode-ask-row");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");
    let h = sessions.held("s-first").unwrap();
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r1", "")
        .expect("a narrowing needs nobody's confirmation");
    assert_eq!(h.config().mode, Mode::READ_ONLY);
    assert_eq!(session_row(&path, "s-first"), Some(Mode::READ_ONLY.name));
}

fn deciding_head(h: &mut Harness) -> letibot_sessionlog::hub::Attached {
    h.hub.attach(
        "tui",
        "dead",
        letibot_sessionlog::protocol::Caps {
            can_decide: true,
            ..Default::default()
        },
        0,
    )
}

/// An ask the asker stopped waiting for is TAKEN BACK, and that is a refusal: a late yes on it
/// is refused, the point does not move, and the log names what happened. Otherwise a late yes
/// would apply `allow-all` for nobody.
#[test]
fn a_taken_back_ask_is_refused_and_a_late_yes_settles_nothing() {
    let dir = Scratch::new("mode-withdraw");
    let (mut h, parent, path) = child_at(&dir, "s-parent-sub-1", Mode::WRITES_ALLOWED);
    *parent.lock().unwrap_or_else(|e| e.into_inner()) = Mode::ALLOW_ALL;
    let row_before = session_row(&path, "s-parent-sub-1");
    let head = deciding_head(&mut h);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
        .expect("the child may stand where its parent does");

    h.withdraw_mode_confirm("r1", "head-bridge", "bridge")
        .expect("the asker takes its own question back");
    assert!(
        warnings(&h.hub, "mode_withdrawn")
            .iter()
            .any(|w| w.contains("taken back before anybody answered")),
        "the log names it: {:?}",
        warnings(&h.hub, "mode_withdrawn")
    );
    // A late answer on it settles nothing - not the person's own yes.
    let late = h
        .answer_mode_confirm("head-bridge:r1", true, &head.head_id, "dead")
        .expect_err("a consent to a question the asker no longer asks is input from nowhere");
    assert!(
        late.contains("no mode confirmation is open"),
        "and the refusal says so: {late}"
    );
    assert_eq!(
        h.config().mode,
        Mode::WRITES_ALLOWED,
        "the point did not move"
    );
    assert_eq!(
        session_row(&path, "s-parent-sub-1"),
        row_before,
        "nor the row a resume reads"
    );

    // And the take-back itself is refused once there is nothing to take back.
    let again = h
        .withdraw_mode_confirm("r1", "head-bridge", "bridge")
        .expect_err("nothing is open");
    assert!(again.contains("takes back nothing"), "{again}");
}

/// Only the head that asked takes its question back, and only by the id it asked under: another
/// head's take-back, or another id, leaves the ask open for the person it was put in front of.
#[test]
fn only_the_asker_takes_its_own_ask_back_by_its_own_id() {
    let dir = Scratch::new("mode-withdraw-asker");
    let (mut h, parent, _path) = child_at(&dir, "s-parent-sub-1", Mode::WRITES_ALLOWED);
    *parent.lock().unwrap_or_else(|e| e.into_inner()) = Mode::ALLOW_ALL;
    let head = deciding_head(&mut h);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
        .expect("asked");
    for (ask, by) in [("r1", head.head_id.as_str()), ("r2", "head-bridge")] {
        let refused = h
            .withdraw_mode_confirm(ask, by, "somebody")
            .expect_err("a take-back that is not the asker's own");
        assert!(
            refused.contains("only the head that asked"),
            "({ask}, {by}): {refused}"
        );
    }
    h.answer_mode_confirm("head-bridge:r1", true, &head.head_id, "dead")
        .expect("the ask is still open, so the person's yes still applies it");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
}

/// A retry after a take-back asks again, and the second ask is the one that is open: the first
/// is closed and nothing of it is left for the retry to settle. Narrowing still applies without
/// a question.
#[test]
fn a_retry_after_a_take_back_asks_afresh_and_narrowing_still_asks_nobody() {
    let dir = Scratch::new("mode-withdraw-retry");
    let (mut h, parent, _path) = child_at(&dir, "s-parent-sub-1", Mode::WRITES_ALLOWED);
    *parent.lock().unwrap_or_else(|e| e.into_inner()) = Mode::ALLOW_ALL;
    let head = deciding_head(&mut h);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
        .expect("asked");
    h.withdraw_mode_confirm("r1", "head-bridge", "bridge")
        .expect("taken back");
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r2", "")
        .expect("asked again");
    assert_eq!(
        h.config().mode,
        Mode::WRITES_ALLOWED,
        "two asks moved nothing"
    );
    let stale = h
        .answer_mode_confirm("head-bridge:r1", true, &head.head_id, "dead")
        .expect_err("the first ask is closed, and the retry did not reopen it");
    assert!(stale.contains("not `head-bridge:r1`"), "{stale}");
    h.answer_mode_confirm("head-bridge:r2", true, &head.head_id, "dead")
        .expect("the retry is the open question, and the person's yes on it applies");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);

    // Narrowing is nobody's to confirm, take-back or no take-back.
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r3", "")
        .expect("a narrowing needs nobody's confirmation");
    assert_eq!(h.config().mode, Mode::READ_ONLY);
    assert!(
        warnings(&h.hub, "mode_set")
            .iter()
            .any(|w| w.contains(Mode::READ_ONLY.name)),
        "and the move is legible afterwards: {:?}",
        warnings(&h.hub, "mode_set")
    );
}

/// Every door that moves a point leaves the session's row at the point it moved to.
#[test]
fn every_mode_door_writes_the_session_row() {
    let dir = Scratch::new("mode-every-door");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");

    // The idle `/mode`.
    sessions.dispatch("s-first", &mode_command("read-only", false));
    assert_eq!(session_row(&path, "s-first"), Some(Mode::READ_ONLY.name));

    // The `/mode` a running turn takes.
    let h = sessions.held("s-first").unwrap();
    let tui = h.hub.attach(
        "tui",
        "dead",
        letibot_sessionlog::protocol::Caps {
            can_decide: true,
            ..Default::default()
        },
        0,
    );
    h.hub.submit(
        &tui.head_id,
        "m2",
        0,
        letibot_sessionlog::hub::CommandKind::Mode {
            name: "writes-allowed".into(),
            consented: false,
        },
    );
    h.apply_queued_mode();
    assert_eq!(
        session_row(&path, "s-first"),
        Some(Mode::WRITES_ALLOWED.name)
    );

    // The ask door, applied at once.
    h.ask_mode_confirm("always-ask", "head-bridge", "bridge", "r3", "")
        .unwrap();
    assert_eq!(session_row(&path, "s-first"), Some(Mode::ALWAYS_ASK.name));

    // The ask door with a person's yes, from a head that was asked.
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r4", "")
        .expect("another head may decide");
    h.answer_mode_confirm("head-bridge:r4", true, &tui.head_id, "dead")
        .expect("the person says yes");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
    let rows = crate::modes::ModeStore::load(&path);
    let (m, when) = rows.session("s-first").expect("a row");
    assert_eq!(m.name, Mode::ALLOW_ALL.name);
    assert!(when.is_some(), "with the answer beside it");
}

/// A seat's `leticode_mode` is a verb on ONE conversation, so the ask door writes that
/// session's row and NOT the project's. The project's standing point is what a head's `/mode`
/// records — the operator typed it there, and it is what every later session in that checkout
/// opens on. A daemon holding a dozen package sessions in one tree must not have one of them move
/// it, and the report's `wt/mcp-e2e-r39` row is exactly that: a seat changed one session and the
/// project moved with it.
#[test]
fn the_ask_door_moves_the_session_and_leaves_the_project_to_a_head() {
    let dir = Scratch::new("mode-ask-session-only");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let ws = cfg.workspace.clone();
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("a root session opens, which is what the ask door stands in for");
    let h = sessions
        .held("s-first")
        .expect("the daemon holds the session it opened first");

    // Narrowing: the one move that asks nobody, and the one the report asked for.
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r-narrow", "")
        .expect("a narrowing is applied, not refused");
    assert_eq!(h.config().mode, Mode::READ_ONLY, "this session moved");
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        rows.session("s-first").map(|(m, _)| m),
        Some(Mode::READ_ONLY),
        "the session's own row is what a resume reads back"
    );
    assert!(
        !rows.is_set(&ws),
        "a seat's ask wrote the project's standing point: {:?}",
        rows.for_project(&ws).name
    );

    // Widening: the same door, with a person's yes at the end of it — still this session alone.
    let tui = h.hub.attach(
        "tui",
        "dead",
        letibot_sessionlog::protocol::Caps {
            can_decide: true,
            ..Default::default()
        },
        0,
    );
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-widen", "")
        .expect("a widening is asked for, not refused");
    assert_eq!(
        h.config().mode,
        Mode::READ_ONLY,
        "a widening moved the point before anybody was asked to confirm it"
    );
    h.answer_mode_confirm("head-bridge:r-widen", true, &tui.head_id, "dead")
        .expect("the yes lands on the confirmation this ask opened");
    assert_eq!(
        h.config().mode,
        Mode::ALLOW_ALL_HERE,
        "the widening the ask asked for is in force"
    );
    let rows = crate::modes::ModeStore::load(&path);
    let (m, when) = rows.session("s-first").expect("the session's own row");
    assert_eq!(
        m.name,
        Mode::ALLOW_ALL.name,
        "the row keeps the name that was asked for; the consented point in force is derived from \
         it and the answer beside it at the next open"
    );
    assert!(when.is_some(), "with the answer beside it");
    assert!(
        !rows.is_set(&ws),
        "a person's YES to a seat's ask is still not the project's record: {:?}",
        rows.for_project(&ws).name
    );

    // A head's `/mode` is the door that DOES record it: the operator typed it, and the next
    // session in this checkout opens on what it wrote.
    sessions.dispatch("s-first", &mode_command("read-only", false));
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        rows.for_project(&ws).name,
        Mode::READ_ONLY.name,
        "the head's /mode stopped recording the project"
    );
    assert_eq!(session_row(&path, "s-first"), Some(Mode::READ_ONLY.name));

    // A parent's narrowing, on a child. The child's effective point is on its own row, with
    // `point_from` saying whose it is, so the store can answer what a child ran at and a restore
    // reads it. A row marked `inherited` is a record, read as a copy of the ceiling by the next
    // open, so it never becomes the child's own word and a parent that narrows still narrows it.
    let (mut child, parent, path) = child_at(&dir, "s-parent-sub-9", Mode::WRITES_ALLOWED);
    *parent.lock().unwrap() = Mode::READ_ONLY;
    child.follow_its_parent();
    assert!(
        child.config().mode.no_wider_than(Mode::READ_ONLY),
        "the child followed its parent down"
    );
    assert_eq!(
        session_row(&path, "s-parent-sub-9"),
        Some(Mode::READ_ONLY.name),
        "the row is the record of the point it OPENED at, which is this project's - a follow writes \
         nothing"
    );
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        rows.point_from("s-parent-sub-9").as_deref(),
        Some(crate::modes::POINT_INHERITED),
        "and it says the point was handed down"
    );
    // Its own `/mode` is a choice, and that one is recorded as one: the parent goes back up, the
    // child follows it (the row still says what it opened at), and then narrows itself.
    *parent.lock().unwrap() = Mode::ALLOW_ALL_HERE;
    child.follow_its_parent();
    assert_eq!(child.config().mode.name, Mode::ALLOW_ALL_HERE.name);
    assert_eq!(
        session_row(&path, "s-parent-sub-9"),
        Some(Mode::READ_ONLY.name),
        "still the open's record, not a choice"
    );
    child
        .move_mode(Mode::READ_ONLY, false)
        .expect("its own narrowing");
    assert_eq!(
        session_row(&path, "s-parent-sub-9"),
        Some(Mode::READ_ONLY.name)
    );
    assert_eq!(
        crate::modes::ModeStore::load(&path)
            .point_from("s-parent-sub-9")
            .as_deref(),
        None,
        "and the mark is gone the moment the point is the child's own"
    );
}

/// The report's own defect (cc@dead #3904): the operator switched a session to `allow-all`
/// mid-run and its RUNNING children went on raising `bash` asks. A child that never chose a point
/// follows its parent up, and it does so where the round loop reads it - `follow_its_parent` is
/// called before every tool-call batch, so the next `bash` is admitted.
#[test]
fn a_parent_switched_to_allow_all_stops_asking_its_child() {
    let dir = Scratch::new("child-mode-parent-up");
    let (mut h, parent, _path) = askable_child(&dir, "s-parent-sub-up", Mode::WRITES_ALLOWED);
    let at = h.workspace().display().to_string();
    let verdict = |h: &Harness| {
        let args = serde_json::json!({ "command": "ls" });
        let call = letibot_tools::GateCall {
            name: "bash",
            access: letibot_tools::Access::Exec,
            args: &args,
            turn_id: "t1",
            call_id: "c1",
            workspace: &at,
            target_exists: None,
            scripts: &[],
            preview: &[],
        };
        h.runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&call)
    };
    assert!(
        matches!(verdict(&h), letibot_tools::GateDecision::Refuse { .. }),
        "at `writes allowed` a command is a card: this is the state the report found the child in"
    );

    // The operator's `/mode allow-all`, consented once, on the parent.
    *parent.lock().unwrap() = Mode::ALLOW_ALL_HERE;
    h.follow_its_parent();
    assert_eq!(
        h.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the child follows its parent up: it never chose a point"
    );
    assert_eq!(
        verdict(&h),
        letibot_tools::GateDecision::Admit,
        "and the next `bash` is admitted, not put in front of anybody"
    );
    let said = warnings(&h.hub, "mode_set");
    assert!(
        said.iter().any(|w| w.contains(&format!(
            "the parent moved to `{}`",
            Mode::ALLOW_ALL_HERE.name
        ))),
        "the log says why the child moved: {said:?}"
    );
    // The parent's answer is behind the point, so the child is not asked a second time.
    assert!(
        !warnings(&h.hub, "mode_unconfirmed")
            .iter()
            .any(|w| w.contains("confirmation"))
            && !warnings(&h.hub, "mode_declined")
                .iter()
                .any(|w| w.contains("declined")),
        "a child inheriting a consented point asks nobody"
    );
    assert_eq!(h.mode_source(), "followed its parent up");
}

/// A child that was given a point of its own keeps it when its parent widens: the ceiling still
/// holds it from below, and its own word holds it from above (the order is the child's own, then
/// the parent's, then the tree's).
#[test]
fn a_child_that_chose_its_own_point_keeps_it_when_the_parent_widens() {
    let dir = Scratch::new("child-mode-own");
    let (mut h, parent, path) = child_at(&dir, "s-parent-sub-own", Mode::WRITES_ALLOWED);
    h.move_mode(Mode::READ_ONLY, false)
        .expect("the child picks its own point");
    assert_eq!(
        session_row(&path, "s-parent-sub-own"),
        Some(Mode::READ_ONLY.name)
    );

    *parent.lock().unwrap() = Mode::ALLOW_ALL_HERE;
    h.follow_its_parent();
    assert_eq!(
        h.config().mode,
        Mode::READ_ONLY,
        "the point it chose is not taken back by a parent's widening"
    );
    // And the ceiling still narrows it: a child may not be wider than its parent.
    *parent.lock().unwrap() = Mode::ALWAYS_ASK;
    h.follow_its_parent();
    assert!(
        h.config().mode.no_wider_than(Mode::ALWAYS_ASK),
        "down is every child's, at {}",
        h.config().mode.name
    );
}

/// `/mode` while the head views a CHILD applies to that child and to nothing else: the command is
/// the child's own, so the parent's point is untouched and a later move there does not reach it.
#[test]
fn a_mode_on_the_viewed_child_moves_only_that_child() {
    let dir = Scratch::new("child-mode-viewed");
    let (mut h, parent, path) = child_at(&dir, "s-parent-sub-viewed", Mode::WRITES_ALLOWED);
    // The head is viewing the child: its `/mode` is submitted to the child's own hub.
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    h.hub.submit(
        &head.head_id,
        "m1",
        0,
        letibot_sessionlog::hub::CommandKind::Mode {
            name: "read-only".into(),
            consented: false,
        },
    );
    h.apply_queued_mode();
    assert_eq!(h.config().mode, Mode::READ_ONLY, "the child moved");
    assert_eq!(
        *parent.lock().unwrap(),
        Mode::WRITES_ALLOWED,
        "and its parent did not"
    );
    assert_eq!(
        session_row(&path, "s-parent-sub-viewed"),
        Some(Mode::READ_ONLY.name),
        "a point somebody set on the child is the child's own row"
    );
    // Its own from then on: the parent widening does not take it back.
    *parent.lock().unwrap() = Mode::ALLOW_ALL_HERE;
    h.follow_its_parent();
    assert_eq!(h.config().mode, Mode::READ_ONLY);
}

/// A child OPENED after the switch opens at it - the other half of the report: the point a spawn
/// reads is the parent's live one, not the `base` its config was cloned from at open.
#[test]
fn a_child_opened_after_the_switch_opens_at_the_new_point() {
    let dir = Scratch::new("child-mode-after");
    let (parts, cfg, registry, _path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");
    sessions.open("s-root").expect("the parent opens");
    sessions
        .held("s-root")
        .unwrap()
        .set_mode(Mode::ALLOW_ALL_HERE)
        .expect("the operator's switch");
    sessions
        .open("s-root-sub-1")
        .expect("a child opens after it");
    let h = sessions.held("s-root-sub-1").unwrap();
    assert_eq!(
        h.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the child opened at the point its parent is at now"
    );
    assert_eq!(
        h.parent_mode().map(|m| m.name),
        Some(Mode::ALLOW_ALL_HERE.name)
    );
}

/// The switch survives a restart, and so does the tree under it: the parent's row carries the
/// operator's answer, and a child with no row of its own comes back under that ceiling.
#[test]
fn a_switched_tree_survives_a_restart() {
    let dir = Scratch::new("child-mode-restart");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    let rows = crate::modes::ModeStore::load(&path);
    rows.set_session("s-root", Mode::ALLOW_ALL, Some("2026-01-01T00:00:00Z"))
        .expect("the row the operator's answer is written to");
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the first session opens");
    sessions.open("s-root").expect("the parent reopens");
    assert_eq!(
        sessions.held("s-root").unwrap().config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the session's own row, with the consent beside it"
    );
    sessions
        .open("s-root-sub-1")
        .expect("a child opens under it");
    assert_eq!(
        sessions.held("s-root-sub-1").unwrap().config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "and the child comes back at the ceiling it stands in"
    );
    // REVERSED on purpose. This asserted that a child had NO row of its own, on the doctrine that a
    // point a child did not choose is not its own record. The operator's rule is the other one: the
    // child's effective point IS recorded, so the store can answer what a child ran at (not one of
    // the night's children had a row, and nothing recorded their point either) and a restore reads
    // it. The row says whose it is, which is what keeps the old doctrine: `inherited` is a RECORD,
    // and a later open treats it as a copy of the ceiling, so a parent that narrows still narrows
    // the child.
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        session_row(&path, "s-root-sub-1"),
        Some(Mode::ALLOW_ALL.name),
        "the child's row records the point it opened at"
    );
    assert_eq!(
        rows.point_from("s-root-sub-1").as_deref(),
        Some(crate::modes::POINT_INHERITED),
        "and says it was handed down rather than chosen"
    );
    assert_eq!(
        rows.session("s-root-sub-1")
            .and_then(|(_, when)| when)
            .as_deref(),
        Some("2026-01-01T00:00:00Z"),
        "with the operator's own instant beside it, quoted from the parent's row"
    );
}

/// Say which seat started a session, the way `Bridge::record_starter` does when it opens one.
/// The restore rule keys on this column, so these tests write it rather than reaching past the
/// store.
fn started(path: &std::path::Path, id: &str, seat: &str) {
    let store = letibot_tokencore::Store::open(path).expect("the store opens");
    store
        .set_session_starter(id, seat)
        .expect("the row the session's open wrote takes a starter");
}

/// The seat that STARTED a session may put back an `allow-all` the operator confirmed on it:
/// the record of that answer is the evidence. The first `allow-all` still goes to a head, the
/// restore writes the original instant, and no question is left open behind it.
#[test]
fn the_seat_that_started_a_session_puts_back_a_confirmed_allow_all_with_no_card() {
    let dir = Scratch::new("mode-restore-own-seat");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("a root session opens, which is what writes its row");
    let seat = "lab2x1/cc-r418";
    started(&path, "s-first", seat);
    let h = sessions
        .held("s-first")
        .expect("the daemon holds the session it opened first");
    let head = deciding_head(h);

    // The FIRST `allow-all` still asks a person, whoever is asking: a seat's own word about whose
    // session it started is not an answer to whether this box may run without a gate.
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-first", seat)
        .expect("the ask goes out to the session's heads");
    assert_eq!(
        h.config().mode,
        Mode::ALWAYS_ASK,
        "a first `allow-all` moved the point before anybody answered it"
    );
    assert!(
        warnings(&h.hub, "mode_restored").is_empty(),
        "nothing had been confirmed on this session, so there was nothing to restore"
    );
    h.answer_mode_confirm("head-bridge:r-first", true, &head.head_id, "dead")
        .expect("the operator says yes in a head");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
    let confirmed = crate::modes::ModeStore::load(&path)
        .session("s-first")
        .expect("the session's own row")
        .1
        .expect("the answer is written beside the point it opened");

    // Then the point is lost - a reopen, a narrowing, the bug the report is about. The drop takes
    // the point's own answer with it, which is exactly why the confirm is kept where a move cannot
    // reach it.
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r-drop", seat)
        .expect("a narrowing asks nobody");
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        rows.session("s-first").map(|(m, _)| m),
        Some(Mode::READ_ONLY)
    );
    assert_eq!(
        rows.session("s-first").expect("the row").1,
        None,
        "the point's own answer went with the point: this is the fact the restore stands on"
    );

    // The same seat asks again, and nobody is asked.
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-again", seat)
        .expect("the seat that started this session puts its own confirmed point back");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE, "the point is back");
    assert!(
        h.mode_confirm.is_none(),
        "a question that was never put in front of anybody is not left open on the session"
    );
    let restored = warnings(&h.hub, "mode_restored");
    assert!(
        restored.iter().any(|w| w.contains(&confirmed)),
        "the log names the confirm the restore stood on: {restored:?}"
    );
    assert_eq!(
        warnings(&h.hub, "mode_confirmed").len(),
        1,
        "the person who answered the first time was not asked a second time"
    );

    // And the record says WHEN the word was given, not when the seat asked again - the same pair a
    // resume reads to re-derive the consented point (`harness/open.rs`).
    let (m, when) = crate::modes::ModeStore::load(&path)
        .session("s-first")
        .expect("the row a resume reads");
    assert_eq!(m.name, Mode::ALLOW_ALL.name);
    assert_eq!(
        when.as_deref(),
        Some(confirmed.as_str()),
        "the original instant"
    );
    let store = letibot_tokencore::Store::open(&path).expect("the store opens");
    assert_eq!(
        store
            .session_allow_all_confirmed("s-first")
            .expect("a read"),
        Some(confirmed),
        "and the stamp that outlives the point is the same answer, once"
    );
}

/// A mode confirmation belongs to a PERSON. The bridge attaches a `remote` head per session
/// with `can_decide` set - it has to, or a gate card could not reach it - so "every head that can
/// decide" includes the very program asking, and a second connection of it is no better. The card
/// went to `letibot-mcp`'s own head on mac1 and waited out the asker's patience, because nobody
/// was ever going to answer it.
#[test]
fn a_bridge_head_is_never_the_one_asked_to_confirm() {
    let dir = Scratch::new("mode-confirmer-kinds");
    let (parts, cfg, registry, _path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    let mut sessions =
        crate::sessions::Sessions::open_first(&parts, cfg, registry).expect("a root session opens");
    let h = sessions.held("s-first").expect("held");
    let deciding = letibot_sessionlog::protocol::Caps {
        can_decide: true,
        ..Default::default()
    };
    let bridge = h.hub.attach("remote", "letibot-mcp", deciding.clone(), 0);

    // No person's head: refused at once, with nothing opened for anybody to answer.
    let e = h
        .ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
        .expect_err("the bridge's own head is not a person to ask");
    assert!(e.contains("no head to confirm on"), "{e}");
    assert!(
        h.mode_confirm.is_none(),
        "no card was opened for the bridge to answer itself"
    );

    // A person's head is, and the card is put in front of it and nobody else.
    let person = h.hub.attach("tui", "dead", deciding, 0);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r2", "")
        .expect("a person is at a head");
    let asked = h
        .mode_confirm
        .as_ref()
        .expect("the ask is open")
        .asked
        .clone();
    assert_eq!(
        asked,
        vec![person.head_id.clone()],
        "the card went to the person and not to the bridge's own head"
    );
    assert!(
        !asked.contains(&bridge.head_id),
        "the program that asked is never a confirmer"
    );
}

/// The other half of the rule: a session the operator never confirmed is NOT put on `allow-all`
/// by the seat that started it. Being the starter is not a credential - the record of somebody's
/// answer is - and with nobody to ask the ask is refused outright rather than applied.
#[test]
fn a_session_the_operator_never_confirmed_still_asks_a_person() {
    let dir = Scratch::new("mode-restore-never-confirmed");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let mut sessions =
        crate::sessions::Sessions::open_first(&parts, cfg, registry).expect("a root session opens");
    let seat = "lab2x1/cc-r418-never";
    started(&path, "s-first", seat);
    let h = sessions.held("s-first").expect("held");

    let e = h
        .ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", seat)
        .expect_err("this seat started the session and has no answer on record for it");
    assert!(
        e.contains("needs the operator's confirmation"),
        "and the refusal still names the head to open: {e}"
    );
    assert_eq!(h.config().mode, Mode::ALWAYS_ASK, "nothing moved");
    assert!(
        warnings(&h.hub, "mode_restored").is_empty(),
        "the starter alone is not evidence: {:?}",
        warnings(&h.hub, "mode_restored")
    );

    // With a head to ask, the same ask opens a question - and only the person's yes moves it.
    let head = deciding_head(h);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r2", seat)
        .expect("a head may be asked");
    assert_eq!(
        h.config().mode,
        Mode::ALWAYS_ASK,
        "the ask moved nothing by itself"
    );
    assert!(
        h.mode_confirm.is_some(),
        "the question is open for the person it was put in front of"
    );
    h.answer_mode_confirm("head-bridge:r2", true, &head.head_id, "dead")
        .expect("the yes lands on the ask that opened it");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
}

/// The seat half: the confirm is the session's AND the restore belongs to the seat that
/// started it. Another seat naming the same session gets the head confirm, not the record - and the
/// seat that started it still gets its restore afterwards.
#[test]
fn another_seats_restore_of_a_confirmed_allow_all_is_refused() {
    let dir = Scratch::new("mode-restore-other-seat");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let mut sessions =
        crate::sessions::Sessions::open_first(&parts, cfg, registry).expect("a root session opens");
    let seat = "lab2x1/cc-r418-owner";
    started(&path, "s-first", seat);
    let h = sessions.held("s-first").expect("held");
    let head = deciding_head(h);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-first", seat)
        .expect("the first ask goes to a head");
    h.answer_mode_confirm("head-bridge:r-first", true, &head.head_id, "dead")
        .expect("the operator says yes");
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r-drop", seat)
        .expect("then it is lost");
    assert_eq!(h.config().mode, Mode::READ_ONLY);

    // A different seat, the same session, the same confirmed point: no restore, a card.
    h.ask_mode_confirm(
        "allow-all",
        "head-bridge",
        "bridge",
        "r-stranger",
        "lab2x1/cc-somebody-else",
    )
    .expect("another seat gets the thing every ask used to get: a question for a person");
    assert_eq!(
        h.config().mode,
        Mode::READ_ONLY,
        "a stranger's word did not move the point"
    );
    assert!(
        h.mode_confirm.is_some(),
        "the question is open, which is what a stranger's ask is"
    );
    assert!(
        warnings(&h.hub, "mode_restored").is_empty(),
        "nothing was restored on the strength of another seat's claim: {:?}",
        warnings(&h.hub, "mode_restored")
    );

    // The seat that started it asks, and the point comes back with no card behind it.
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-owner", seat)
        .expect("the starter's own ask is the one the record answers");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);
    assert_eq!(warnings(&h.hub, "mode_restored").len(), 1);
}

/// The evidence half: the record is a SESSION's, not a seat's. A seat that had `allow-all`
/// confirmed on one session it started does not carry that answer into the next one it starts - the
/// operator said yes to that conversation, not to every conversation this bridge opens.
#[test]
fn a_confirm_on_another_session_is_not_evidence() {
    let dir = Scratch::new("mode-restore-other-session");
    let (parts, cfg, registry, path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let seat = "lab2x1/cc-r418-two";
    let mut sessions =
        crate::sessions::Sessions::open_first(&parts, cfg, registry).expect("a root session opens");
    started(&path, "s-first", seat);
    let h = sessions.held("s-first").expect("held");
    let head = deciding_head(h);
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-first", seat)
        .expect("the first ask goes to a head");
    h.answer_mode_confirm("head-bridge:r-first", true, &head.head_id, "dead")
        .expect("the operator says yes on THIS session");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE);

    // The same seat's other session, which nobody has ever confirmed.
    sessions
        .open("s-root")
        .expect("the daemon's other root opens");
    started(&path, "s-root", seat);
    let other = sessions.held("s-root").expect("held");
    assert_eq!(
        other.config().mode,
        Mode::ALWAYS_ASK,
        "it opened at the daemon's point, not at the other session's"
    );
    let other_head = deciding_head(other);
    other
        .ask_mode_confirm("allow-all", "head-bridge", "bridge", "r-second", seat)
        .expect("the ask goes to this session's heads");
    assert_eq!(
        other.config().mode,
        Mode::ALWAYS_ASK,
        "the answer given for `s-first` did not move `s-root`"
    );
    assert!(
        other.mode_confirm.is_some(),
        "the question is open here, as it is for any first `allow-all`"
    );
    assert!(
        warnings(&other.hub, "mode_restored").is_empty(),
        "a confirm recorded on another session is not this session's evidence: {:?}",
        warnings(&other.hub, "mode_restored")
    );
    // And a person's yes here is this session's own answer, from now on.
    other
        .answer_mode_confirm("head-bridge:r-second", true, &other_head.head_id, "dead")
        .expect("the operator says yes for this session");
    assert_eq!(other.config().mode, Mode::ALLOW_ALL_HERE);
}

/// A child whose gate can be asked what it would do with a command: the report's fixture.
fn askable_child(
    dir: &Scratch,
    id: &str,
    at: Mode,
) -> (Harness, Arc<std::sync::Mutex<Mode>>, std::path::PathBuf) {
    child_with(dir, id, at, |cfg| {
        // A command is what the report's child raised a card about, so it has to be seated.
        cfg.allow_bash = true;
        cfg.permission = Vec::new();
        // Nobody is attached in a fixture, so an ask would wait out its whole budget; refusing at
        // once is the same verdict, decided without the wait.
        cfg.leticode.automode.unattended = Some("refuse".into());
    })
}

/// How many calls were put to a person: the whole of *no card* is that this stays zero. The
/// adjudicator answers `unavailable`, so a card is also a failed call and not only a count.
type Cards = Arc<std::sync::atomic::AtomicUsize>;

/// A session on this box's byte vocabulary, seated so a command can RUN: `leticode` with `bash`,
/// which is the seat whose commands a Mac can actually start (`--role leticode`, `--bash` - the
/// daemon's own argv in the operator's report).
fn seated(root: &std::path::Path, id: &str, at: Mode) -> Config {
    let mut cfg = Config::for_this_box(root);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(root.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.seat = crate::config::Seat::Leticode;
    cfg.allow_bash = true;
    cfg.mode = at;
    cfg
}

/// Open a session over a `Parts` an earlier open already used, with the card counter this file's
/// three tests read: the tree table the ceiling is read from is the PARENT's, exactly as a spawn
/// finds it (`unbounded.rs`'s fixture, for the same reason).
fn opened(parts: &Parts, cfg: Config, cards: &Cards) -> Harness {
    use std::sync::atomic::Ordering;
    let seen = cards.clone();
    let adjudicator = letibot_tools::adjudicate::AskAdjudicator::new("human:test", move |req| {
        seen.fetch_add(1, Ordering::Relaxed);
        Some(
            letibot_tools::adjudicate::AdjudicationDecision::unavailable(
                req,
                "human:test",
                "this fixture answers no card",
            ),
        )
    });
    let id = cfg.session_id.clone();
    Harness::open_with(parts, cfg, Hub::new(&id), Some(Box::new(adjudicator)), None)
        .expect("the session opens")
}

/// A child's configuration as `HarnessTaskRunner::spawn_child` builds one: this session's config,
/// the id it was minted under, the parent edge, and THE POINT THE SPAWN CELL HOLDS
/// (`crates/harnessd/src/harness/children.rs`, `mode: inherited.map(..).unwrap_or(point)`).
fn child_of_the_live_point(parent: &Harness, id: &str) -> Config {
    let mut cfg = parent.config().clone();
    cfg.session_id = id.to_string();
    cfg.parent_session_id = Some(parent.config().session_id.clone());
    cfg.mode = parent.live_point();
    cfg
}

/// One `bash` call through the runtime the turn loop uses: what the operator's children were
/// refused over. `is_grounded()` is *the command ran and produced output*, as opposed to a card, a
/// refusal or a setup failure.
fn ran_a_command(h: &Harness, command: &str) -> letibot_tools::ToolResult {
    let call = ToolCall {
        id: "c1".into(),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": command }).to_string(),
    };
    h.runtime
        .invoke("t1", &call, &mut letibot_tools::NullToolSink)
}

/// The command these three tests use: the always-ask ssh list. At `writes allowed` the gate
/// answers `Refuse` (a card nobody answered); at `allow-all (this box, consented)` it admits it
/// and the command runs. `ls` is no use here: a reads-only command is admitted at every point.
const CROSSES_THE_BOX: &str = "ssh -o BatchMode=yes -o ConnectTimeout=1 192.0.2.1 true";

/// What the gate would do with a `bash` call, asked without running it: `Admit` is *no card*.
fn gate_verdict(h: &Harness, command: &str) -> letibot_tools::GateDecision {
    let args = serde_json::json!({ "command": command });
    let at = h.workspace().display().to_string();
    let call = letibot_tools::GateCall {
        name: "bash",
        access: letibot_tools::schema::Access::Exec,
        args: &args,
        turn_id: "t1",
        call_id: "c1",
        workspace: &at,
        target_exists: None,
        scripts: &[],
        preview: &[],
    };
    h.runtime
        .gate
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .admit(&call)
}

/// A session a person switched to `allow-all` mid-run (`/mode allow-all` and a yes): every child
/// it spawns after that must run a plain command without a card.
///
/// The seam is the live point, not the row: on a box that builds a boundary the session must
/// stand at `ALLOW_ALL_HERE`, not the bare `Mode::ALLOW_ALL` (a VM confines me), or
/// `Mode::inherited_by` clamps its children to `writes allowed`, whose `exec` is *ask*.
#[test]
fn a_child_of_an_allow_all_parent_runs_exec_without_a_card() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    use std::sync::atomic::Ordering;
    let dir = Scratch::new("child-mode-live-allow-all");
    let cards: Cards = Default::default();
    let parts = Parts::load(&seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED)).expect("parts");
    let mut parent = opened(
        &parts,
        seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED),
        &cards,
    );
    // The operator's `/mode allow-all`, answered yes.
    parent
        .move_mode(Mode::ALLOW_ALL, true)
        .expect("a consented allow-all is legal for this session");
    assert_eq!(
        parent.live_point().name,
        Mode::ALLOW_ALL_HERE.name,
        "the LIVE point is the consented one; a bare `allow-all` here is what the children lost"
    );

    let child = opened(
        &parts,
        child_of_the_live_point(&parent, "s-parent-sub-1"),
        &cards,
    );
    assert_eq!(
        child.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the child is at the point its parent runs at, not clamped out of it"
    );
    let before = cards.load(Ordering::Relaxed);
    assert_eq!(
        gate_verdict(&child, CROSSES_THE_BOX),
        letibot_tools::GateDecision::Admit,
        "the gate should admit the child's command with nothing put in front of a person"
    );
    let ran = ran_a_command(&child, CROSSES_THE_BOX);
    assert!(
        ran.is_grounded(),
        "the child's plain command did not run: {}",
        ran.payload
    );
    assert_eq!(
        cards.load(Ordering::Relaxed) - before,
        0,
        "a card was put to a person over the child's command: {}",
        ran.payload
    );

    // And the store can answer what this child ran at: the operator's second complaint (a night's
    // children had no row at all, so nothing recorded their point either).
    let rows = crate::modes::ModeStore::load(&dir.0.join("sessions.db"));
    assert_eq!(
        session_row(&dir.0.join("sessions.db"), "s-parent-sub-1"),
        Some(Mode::ALLOW_ALL.name),
        "the child's row records the point it ran at"
    );
    assert_eq!(
        rows.point_from("s-parent-sub-1").as_deref(),
        Some(crate::modes::POINT_INHERITED),
        "and says whose it is: handed down, not chosen"
    );
    assert!(
        rows.session("s-parent-sub-1")
            .and_then(|(_, when)| when)
            .is_some(),
        "with the operator's word beside it, so a restore reads `allow-all` and not the VM's point"
    );
    let _ = std::fs::remove_dir_all(&dir.0);
}

/// The other half of the operator's report: the daemon's argv is a NEW session's default and the
/// parent's own row is a person's decision about it, so a daemon that came up at `writes-allowed`
/// (`--mode writes-allowed`, the manual restart) spawns children of a parent whose row says
/// `allow-all` at the CONSENTED point - and the child's own row says so too, so the next restore
/// keeps it.
#[test]
fn a_stored_allow_all_beats_the_daemons_argv_mode_for_a_child() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    use std::sync::atomic::Ordering;
    let dir = Scratch::new("child-mode-argv-vs-row");
    let path = dir.0.join("sessions.db");
    let rows = crate::modes::ModeStore::load(&path);
    rows.set_session("s-parent", Mode::ALLOW_ALL, Some("2026-01-01T00:00:00Z"))
        .expect("the operator's own row");
    let cards: Cards = Default::default();
    let parts = Parts::load(&seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED)).expect("parts");
    let sessions_cfg = seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED);
    let cards_for_parent = cards.clone();
    let parent = {
        use std::sync::atomic::Ordering as O;
        let seen = cards_for_parent.clone();
        let adjudicator =
            letibot_tools::adjudicate::AskAdjudicator::new("human:test", move |req| {
                seen.fetch_add(1, O::Relaxed);
                Some(
                    letibot_tools::adjudicate::AdjudicationDecision::unavailable(
                        req,
                        "human:test",
                        "this fixture answers no card",
                    ),
                )
            });
        Harness::open_with(
            &parts,
            sessions_cfg,
            Hub::new("s-parent"),
            Some(Box::new(adjudicator)),
            None,
        )
        .expect("the parent opens at the row's point, not at the argv's")
    };
    assert_eq!(
        parent.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the recorded row, with the consent beside it, beats `--mode writes-allowed`"
    );

    let child = opened(
        &parts,
        child_of_the_live_point(&parent, "s-parent-sub-1"),
        &cards,
    );
    assert_eq!(child.config().mode.name, Mode::ALLOW_ALL_HERE.name);
    let before = cards.load(Ordering::Relaxed);
    assert_eq!(
        gate_verdict(&child, CROSSES_THE_BOX),
        letibot_tools::GateDecision::Admit,
        "the gate should admit the child's command with nothing put in front of a person"
    );
    let ran = ran_a_command(&child, CROSSES_THE_BOX);
    assert!(
        ran.is_grounded(),
        "the child's plain command did not run: {}",
        ran.payload
    );
    assert_eq!(
        cards.load(Ordering::Relaxed) - before,
        0,
        "a card was put to a person over the child's command"
    );
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        session_row(&path, "s-parent-sub-1"),
        Some(Mode::ALLOW_ALL.name)
    );
    assert_eq!(
        rows.session("s-parent-sub-1")
            .and_then(|(_, when)| when)
            .as_deref(),
        Some("2026-01-01T00:00:00Z"),
        "the child's row quotes the instant the word was given, not the moment it opened"
    );
    let _ = std::fs::remove_dir_all(&dir.0);
}

/// The operator's third shape: a child's own downgrade narrows the point it inherits and nothing
/// else - `no-write` keeps `allow-all` minus write, so its commands still run unasked, and the tool
/// it denied is not seated at all.
#[test]
fn a_childs_deny_list_narrows_the_point_it_inherits() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    use std::sync::atomic::Ordering;
    let dir = Scratch::new("child-mode-deny-list");
    let cards: Cards = Default::default();
    let parts = Parts::load(&seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED)).expect("parts");
    let mut parent = opened(
        &parts,
        seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED),
        &cards,
    );
    parent
        .move_mode(Mode::ALLOW_ALL, true)
        .expect("the operator's own switch");

    let mut child_cfg = child_of_the_live_point(&parent, "s-parent-sub-9");
    child_cfg.downgrade = letibot_tools::schema::Downgrade::parse("no-write").expect("a downgrade");
    let child = opened(&parts, child_cfg, &cards);
    assert_eq!(
        child.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "`no-write` is a downgrade, not a different point: the child keeps what it was handed"
    );
    let before = cards.load(Ordering::Relaxed);
    assert_eq!(
        gate_verdict(&child, CROSSES_THE_BOX),
        letibot_tools::GateDecision::Admit,
        "the gate should admit a downgraded child's plain command with nothing asked"
    );
    let ran = ran_a_command(&child, CROSSES_THE_BOX);
    assert!(ran.is_grounded(), "{}", ran.payload);
    assert_eq!(
        cards.load(Ordering::Relaxed) - before,
        0,
        "a downgraded child's command still runs unasked"
    );
    // And the half it gave up: the write tool is not seated, so the call is refused by name rather
    // than run or asked about.
    let call = ToolCall {
        id: "c2".into(),
        name: "write".into(),
        arguments: serde_json::json!({ "path": "nothing.txt", "content": "x" }).to_string(),
    };
    let wrote = child
        .runtime
        .invoke("t1", &call, &mut letibot_tools::NullToolSink);
    assert!(
        !wrote.is_grounded(),
        "a `no-write` child wrote: {}",
        wrote.payload
    );
    assert!(!dir.0.join("nothing.txt").exists());
    let _ = std::fs::remove_dir_all(&dir.0);
}

/// The seat that starts a session it owns may set `allow-all` at start, with no head: the parent
/// edge is this seat's own conversation (`cc-r625`), and the session has not been prompted yet.
#[test]
fn a_seat_sets_allow_all_at_the_start_of_the_session_it_owns() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    let dir = Scratch::new("mode-owned-start");
    let (parts, mut cfg, registry, path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    cfg.seat = crate::config::Seat::Coder;
    let ws = cfg.workspace.display().to_string();
    registry
        .create_under(
            "s-owned",
            "",
            letibot_sessionlog::registry::SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: "127.0.0.1:1".into(),
                workspace: ws,
            },
            Some("cc-r625".into()),
        )
        .expect("the session entry");
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the daemon opens its first session");
    sessions.open("s-owned").expect("the owned session opens");
    let h = sessions.held("s-owned").expect("held");

    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "lab2x1/cc-r625")
        .expect("the seat that owns the session sets its starting point");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE, "the point moved");
    assert!(
        h.mode_confirm.is_none(),
        "no question was left open for a person"
    );
    assert!(
        warnings(&h.hub, "mode_set")
            .iter()
            .any(|w| w.contains("started this session at `allow-all`")),
        "the log names the start: {:?}",
        warnings(&h.hub, "mode_set")
    );
    let rows = crate::modes::ModeStore::load(&path);
    assert_eq!(
        rows.session("s-owned").map(|(m, _)| m),
        Some(Mode::ALLOW_ALL),
        "the session's own row records it"
    );
    let store = letibot_tokencore::Store::open(&path).expect("the store opens");
    assert!(
        store
            .session_allow_all_confirmed("s-owned")
            .expect("a read")
            .is_some(),
        "and stamps the confirm so a later restore needs no head"
    );
}

/// Bug 2: `leticode_mode allow-all` on the session this seat started must not ask a head, even
/// before the bridge's own `starter` row landed, because the parent edge names this seat and the
/// start recorded the confirm.
#[test]
fn a_session_owned_by_its_parent_edge_restores_allow_all_without_a_head() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    let dir = Scratch::new("mode-owned-restore");
    let (parts, mut cfg, registry, _path) = daemon_at(&dir, Mode::WRITES_ALLOWED);
    cfg.seat = crate::config::Seat::Coder;
    let ws = cfg.workspace.display().to_string();
    registry
        .create_under(
            "s-owned",
            "",
            letibot_sessionlog::registry::SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: "127.0.0.1:1".into(),
                workspace: ws,
            },
            Some("cc-r625".into()),
        )
        .expect("the session entry");
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the daemon opens its first session");
    sessions.open("s-owned").expect("the owned session opens");
    let h = sessions.held("s-owned").expect("held");
    let seat = "lab2x1/cc-r625";
    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", seat)
        .expect("the owned start");
    h.ask_mode_confirm("read-only", "head-bridge", "bridge", "r2", seat)
        .expect("a narrowing asks nobody");
    assert_eq!(h.config().mode, Mode::READ_ONLY);

    h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r3", seat)
        .expect("the owning seat puts its start point back with no head");
    assert_eq!(h.config().mode, Mode::ALLOW_ALL_HERE, "the point is back");
    assert!(
        h.mode_confirm.is_none(),
        "no card was put in front of anybody"
    );
    assert!(
        !warnings(&h.hub, "mode_restored").is_empty(),
        "the log names the restore: {:?}",
        warnings(&h.hub, "mode_restored")
    );
}

/// Bug 3: a session closing cancels a pending mode confirmation, so its card comes down and the
/// ask never holds the close up.
#[test]
fn closing_a_session_cancels_a_pending_mode_confirmation() {
    let dir = Scratch::new("mode-close-cancels");
    let (parts, cfg, registry, _path) = daemon_at(&dir, Mode::ALWAYS_ASK);
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry)
        .expect("the daemon opens its first session");
    let hub = {
        let h = sessions.held("s-first").expect("held");
        let hub = h.hub.clone();
        let _person = deciding_head(h);
        h.ask_mode_confirm("allow-all", "head-bridge", "bridge", "r1", "")
            .expect("a person's head is there to answer");
        assert!(h.mode_confirm.is_some(), "the ask is open");
        hub
    };
    sessions.close(
        "s-first",
        letibot_tools::builtins::task::StopBy::DaemonClose,
    );
    assert!(
        warnings(&hub, "mode_withdrawn")
            .iter()
            .any(|w| w.contains("session closed")),
        "the pending confirmation was not cancelled on close: {:?}",
        warnings(&hub, "mode_withdrawn")
    );
}

/// The vouched move's claim about CONFINEMENT is the substrate's, so it is pinned against what this
/// box built and not against the operating system: a session that opened at a narrower point keeps
/// the boundary it opened with through the move, and the sentence must not also claim nothing
/// confines the box. `wired.rs` pins the same rule live, and skips wherever no guard model serves.
#[test]
fn a_vouched_move_says_the_confinement_the_substrate_holds() {
    // The move measures the boundary, which reads `$HOME`.
    let _env = letibot_testenv::EnvGuard::lock();
    let dir = Scratch::new("move-point-says-the-substrate");
    let cards: Cards = Default::default();
    // Opened at `writes allowed`, so whatever boundary this box builds for a shell WAS built, and a
    // move cannot rebuild it. The assertion reads the measurement, so it has teeth on a box that
    // bounds a session (this Mac's Seatbelt seat, bubblewrap on Linux) and on one that does not.
    let parts = Parts::load(&seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED)).expect("parts");
    let mut parent = opened(
        &parts,
        seated(&dir.0, "s-parent", Mode::WRITES_ALLOWED),
        &cards,
    );
    let bounded = parent.commands_are_bounded();
    let said = parent
        .move_mode(Mode::ALLOW_ALL, true)
        .expect("the operator's own switch");
    eprintln!("the move said: {said} (commands_are_bounded: {bounded})");
    assert!(
        said.contains("confirmation"),
        "a consented move says what it stands on, on any box: {said}"
    );
    assert_eq!(
        said.contains("nothing confining"),
        !bounded,
        "the move says nothing confines it while the substrate bounds it \
         (commands_are_bounded: {bounded}): {said}"
    );
    assert!(
        !(said.contains("nothing confining") && said.contains("keep the substrate")),
        "one sentence said the commands run with nothing confining them AND that the substrate \
         survives the move: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir.0);
}

/// A box that cannot make a command a cgroup of its own seats no `bash` and refuses a confined
/// seat, so a test that runs a command or opens one needs the tree. Held with the environment
/// still: the boundary binds paths under `$HOME`, which another test may move and delete meanwhile.
fn a_scope_tree() -> Option<letibot_testenv::EnvGuard> {
    let env = letibot_testenv::EnvGuard::lock();
    letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().map(|t| t.prune()).is_ok(),
    )
    .map(|()| env)
}
