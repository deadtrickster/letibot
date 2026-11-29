//! A child's permission card is offered to its TREE's shadow. A shadow watches a top-level session
//! (`shadow::watches` refuses a session with a parent), so a subagent has none of its own: without
//! the handoff through `Parts::tree_shadow` its cards reached only the operator, whatever stages
//! the operator had promoted.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

use letibot_tools::adjudicate::{AdjudicationDecision, AdjudicationRequest, Adjudicator};
use letibot_tools::runtime::ViewGrant;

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
        std::fs::create_dir_all(p.join("ws")).unwrap();
        Scratch(p)
    }

    fn ws(&self) -> std::path::PathBuf {
        self.0.join("ws")
    }

    fn db(&self) -> std::path::PathBuf {
        self.0.join("sessions.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The reviewer's answer when it does not block: the permission job's shape, whose default is yes.
const ALLOW: &str = r#"{"block":false,"category":"","reason":""}"#;

/// A judge that answers [`ALLOW`] and counts the questions it was asked.
struct Judge {
    asked: Arc<AtomicUsize>,
}

impl crate::shadow::judge::Judge for Judge {
    fn label(&self) -> String {
        "deepseek".into()
    }

    fn judge(&self, _system: &str, _user: &str) -> Result<String, String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(ALLOW.into())
    }
}

#[derive(Default)]
struct Rows;

impl crate::shadow::record::Recorder for Rows {
    fn row(&self, _title: &str, _body: &str) {}
}

/// `[shadow] enabled = ["permission"]`, `answers = ["reads"]`: what `is_oracle` needs of a root.
fn a_shadow_config() -> crate::shadow::config::ShadowConfig {
    crate::shadow::config::ShadowConfig::from_lines(
        letibot_provider::keys::ShadowLines {
            enabled: vec!["permission".into()],
            answers: Some(vec!["reads".into()]),
            ..Default::default()
        },
        "local".into(),
    )
    .expect("[shadow] as an operator writes it")
}

/// The tree's shadow as a root holds it: the permission job on, `reads` promoted, and a judge that
/// allows. The `Cell` is where a harness finds its own shadow, so this is what a root's `Tend`
/// fills - and what a child reaches through `Parts::tree_shadow`.
fn a_shadow_that_allows() -> (crate::shadow::TreeShadow, Arc<AtomicUsize>) {
    let cfg = a_shadow_config()
        // One fresh call per question: a test wants the answer, not a conversation.
        .with_mode(false, 0);
    let asked = Arc::new(AtomicUsize::new(0));
    let rows: Arc<dyn crate::shadow::record::Recorder> = Arc::new(Rows);
    let shadow = crate::shadow::runner::Shadow::start(
        &cfg,
        "deepseek/fake",
        None,
        rows.clone(),
        &|_, _| {
            Arc::new(Judge {
                asked: asked.clone(),
            })
        },
        &crate::shadow::runner::Timing::of,
        &|_| Box::new(|_, _| {}),
    )
    .expect("the permission job is on");
    let cell: crate::shadow::permission::Cell = Default::default();
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some((Arc::new(shadow), rows));
    (
        crate::shadow::TreeShadow {
            cell,
            answering: crate::shadow::permission::Answering::new(true),
            stages: [crate::shadow::config::Stage::Reads].into(),
        },
        asked,
    )
}

/// The person behind the gate, standing in for the tree's ROOT (`SubagentAdjudicator` posts there):
/// it counts the cards, and refuses every one.
#[derive(Clone, Default)]
struct Person(Arc<AtomicUsize>);

impl Person {
    fn cards(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Adjudicator for Person {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        self.0.fetch_add(1, Ordering::SeqCst);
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

/// A child's config as `HarnessTaskRunner` builds one: the parent's own, its id named as the
/// parent, and the point its parent's spawn cell holds.
fn child_config(dir: &Scratch, id: &str, parent: &str) -> Config {
    let mut cfg = Config::for_this_box(dir.ws());
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.db());
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    // The box's own search key and permission file are the operator's, not this fixture's.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // A `coder` on a Mac cannot be confined, and the boundary is not what this test is about.
    cfg.seat = crate::config::Seat::Coder;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.parent_session_id = Some(parent.into());
    // The point a child of an operator who promoted `reads` stands at: the model decides, so the
    // shadow's allow IS the decision and a card would be the wrong answer.
    cfg.mode = letibot_tools::mode::Mode::AUTO;
    cfg.shadow = a_shadow_config();
    cfg
}

/// The child's out-of-view read, as the card the boundary raises: a path outside its workspace, past
/// the read denylist, which is stage `reads`' subject.
fn an_out_of_view_read(h: &Harness) -> (ViewGrant, Option<String>) {
    let path = std::path::Path::new("/etc/hostname");
    let mut gate = h.runtime.gate.lock().unwrap_or_else(|e| e.into_inner());
    let grant = gate.grant_view(path, "read", letibot_tools::ViewAccess::Read);
    (grant, gate.view_answered_by())
}

/// THE WIRING: a child's in-reach read card is offered to its TREE's shadow and answered by it -
/// the view is granted, nothing is asked of the operator, and the child stands at its parent's
/// point.
#[test]
fn a_childs_in_reach_read_card_is_answered_by_its_parents_shadow() {
    let dir = Scratch::new("child-shadow");
    let cfg = child_config(&dir, "s-child-shadow", "s-parent-shadow");
    let (tree, asked) = a_shadow_that_allows();
    let mut parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    parts.tree_shadow = Some(tree);
    let person = Person::default();
    let h = Harness::open_with(
        &parts,
        cfg,
        Hub::new("s-child-shadow"),
        Some(Box::new(person.clone())),
        None,
    )
    .expect("a child opens at its tree's point");
    assert_eq!(
        h.config().mode.name,
        "automode",
        "the child could not stand at its parent's point"
    );

    let (grant, who) = an_out_of_view_read(&h);
    assert_eq!(
        grant,
        ViewGrant::Granted { writable: false },
        "the child's read was not granted"
    );
    assert_eq!(
        who.as_deref(),
        Some("shadow:deepseek"),
        "the tree's shadow did not answer"
    );
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "the tree's shadow was not asked"
    );
    assert_eq!(person.cards(), 0, "the operator was asked about it");
}

/// The control, and what the wiring buys: with no tree shadow the same child is clamped off its
/// parent's point, and the same read is a card for the person - the shadow was never asked, because
/// a child has no shadow of its own to ask.
#[test]
fn without_a_tree_shadow_the_same_read_is_the_persons() {
    let dir = Scratch::new("child-shadow-none");
    let cfg = child_config(&dir, "s-child-bare", "s-parent-bare");
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    assert!(parts.tree_shadow.is_none(), "a root's parts carry none");
    let person = Person::default();
    let h = Harness::open_with(
        &parts,
        cfg,
        Hub::new("s-child-bare"),
        Some(Box::new(person.clone())),
        None,
    )
    .expect("a child always opens, clamped to the nearest point it can carry");
    assert_ne!(
        h.config().mode.name,
        "automode",
        "a child at automode with no oracle to stand on"
    );

    let (grant, who) = an_out_of_view_read(&h);
    assert!(
        matches!(grant, ViewGrant::Refused(_)),
        "the person refused it: {grant:?}"
    );
    assert_eq!(
        who.as_deref(),
        Some("human:op"),
        "the person answered, and they are the only one who could"
    );
    assert_eq!(person.cards(), 1, "the card was the person's");
}
