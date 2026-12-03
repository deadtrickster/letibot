//! A call on the session's OWN resource - a job, a scope or a subagent this session started,
//! which the tool has checked against what the session holds before the gate was asked. The
//! operator's ruling (2026-12-03): a model is free to manage its own resources, so no point puts
//! such a call to a card - and nothing that refused it before stops refusing it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A `job_kill` as the runtime hands it to the gate: declared exec, no command, a handle.
fn kill<'a>(args: &'a Value) -> GateCall<'a> {
    GateCall {
        name: "job_kill",
        access: Access::Exec,
        args,
        turn_id: "t1",
        call_id: "c1",
        workspace: "/w",
        target_exists: None,
        scripts: &[],
        preview: &[],
    }
}

/// A gate at `mode` whose adjudicator counts what it is asked and answers `allow` to each.
fn gate(mode: crate::mode::Mode) -> (AdjudicatedGate, Arc<AtomicUsize>) {
    let asks = Arc::new(AtomicUsize::new(0));
    let n = asks.clone();
    let adj = AskAdjudicator::new("human:fixture", move |req: &AdjudicationRequest| {
        n.fetch_add(1, Ordering::Relaxed);
        req.options
            .iter()
            .find(|o| o.kind.admits())
            .map(|o| AdjudicationDecision::selected(req, &o.id, "human:fixture", "because"))
    });
    let g = AdjudicatedGate::new(Box::new(adj))
        .with_mode(mode)
        .with_surroundings(pinned());
    (g, asks)
}

/// Every named point that seats a command: the two that ask about each one, the two a model
/// answers, and the two allow-alls.
const SEATS_EXEC: [crate::mode::Mode; 6] = [
    crate::mode::Mode::ALWAYS_ASK,
    crate::mode::Mode::WRITES_ALLOWED,
    crate::mode::Mode::AUTO,
    crate::mode::Mode::AUTO_EDITS,
    crate::mode::Mode::ALLOW_ALL,
    crate::mode::Mode::ALLOW_ALL_HERE,
];

/// The ruling, at every point that lets the session start a job: the kill of one it started is
/// admitted with nobody asked, and the row says that is why.
#[test]
fn a_kill_of_the_sessions_own_job_raises_no_card_at_any_point_that_seats_exec() {
    for mode in SEATS_EXEC {
        let (mut g, asks) = gate(mode);
        let d = g.admit_own(&kill(&json!({"job": "j65"})));
        assert!(matches!(d, GateDecision::Admit), "{}: {d:?}", mode.name);
        assert_eq!(
            asks.load(Ordering::Relaxed),
            0,
            "{}: nobody was asked",
            mode.name
        );
        let row = &g.log[0];
        assert_eq!(row.decision.by, "gate:owned", "{}", mode.name);
        assert!(!row.asked, "{}", mode.name);
        assert_eq!(
            row.ownership.as_deref(),
            Some("own_resource"),
            "{}",
            mode.name
        );
        assert!(
            row.decision.basis.contains("`j65`"),
            "{}: the row names the handle: {}",
            mode.name,
            row.decision.basis
        );
    }
}

/// A handle the tool could not place is not the session's, and the ordinary door is the call it
/// always was: at the two points that ask about a command, it asks.
#[test]
fn the_same_kill_through_the_ordinary_door_is_judged_as_it_always_was() {
    for mode in [
        crate::mode::Mode::ALWAYS_ASK,
        crate::mode::Mode::WRITES_ALLOWED,
    ] {
        let (mut g, asks) = gate(mode);
        let d = g.admit(&kill(&json!({"job": "s-other-session-sub-3"})));
        assert_eq!(asks.load(Ordering::Relaxed), 1, "{} asks", mode.name);
        assert!(matches!(d, GateDecision::Admit), "{}: {d:?}", mode.name);
        assert_ne!(
            g.log[0].ownership.as_deref(),
            Some("own_resource"),
            "{}: nothing said it was the session's",
            mode.name
        );
    }
}

/// The card the ladder does raise about a kill names the handle, not `<no target argument>`: a
/// person asked about `job_kill` is being asked about one job.
#[test]
fn a_card_about_a_kill_names_the_handle_it_is_about() {
    let (mut g, _) = gate(crate::mode::Mode::ALWAYS_ASK);
    let req = g.request_for(&kill(&json!({"job": "s-other-session-sub-3"})));
    assert_eq!(req.target, "s-other-session-sub-3");
    assert!(
        req.summary.contains("`s-other-session-sub-3`"),
        "{}",
        req.summary
    );
    let req = g.request_for(&kill(&json!({"scope": "turn"})));
    assert_eq!(req.target, "turn");
}

/// A point that seats no command seats no kill either, own job or not: read-only is unchanged.
#[test]
fn a_point_that_seats_no_exec_refuses_it_as_before() {
    let (mut g, asks) = gate(crate::mode::Mode::READ_ONLY);
    match g.admit_own(&kill(&json!({"job": "j65"}))) {
        GateDecision::Refuse {
            outcome: ToolOutcome::NotRun { why },
            ..
        } => assert!(why.contains("seats no exec"), "{why}"),
        other => panic!("read-only refuses it: {other:?}"),
    }
    assert_eq!(asks.load(Ordering::Relaxed), 0);
}

/// The operator's `deny` for the tool outranks the ruling, as it outranks every mode.
#[test]
fn a_permission_deny_still_refuses_a_kill_of_the_sessions_own_job() {
    let (mut g, asks) = gate(crate::mode::Mode::ALWAYS_ASK);
    g = g.with_permission(vec![crate::permission::Rule::new(
        "job_kill",
        "*",
        crate::permission::Action::Deny,
    )]);
    let d = g.admit_own(&kill(&json!({"job": "j65"})));
    assert!(matches!(d, GateDecision::Refuse { .. }), "{d:?}");
    assert_eq!(g.log[0].decision.by, "gate:permission");
    assert_eq!(asks.load(Ordering::Relaxed), 0);
}

/// An `adjudicate_` layer's word is the operator's whatever the session owns: a floor of `ask`
/// still reaches a person, and a trapped one still refuses.
#[test]
fn a_floor_still_reaches_a_person_and_a_trapped_one_still_refuses() {
    struct Layer(Floored);
    impl FloorHook for Layer {
        fn floor(&self, _action: &letibot_plugin::adjudicate::Action) -> Floored {
            self.0.clone()
        }
    }
    let raised = Layer(Floored::Raised {
        intents: vec!["execute_code".into()],
        floor: letibot_plugin::adjudicate::Floor::Ask,
        by: "prod-floor".into(),
    });
    let (g, asks) = gate(crate::mode::Mode::ALWAYS_ASK);
    let mut g = g.with_floor_hook(Arc::new(raised));
    assert!(matches!(
        g.admit_own(&kill(&json!({"job": "j65"}))),
        GateDecision::Admit
    ));
    assert_eq!(
        asks.load(Ordering::Relaxed),
        1,
        "the floor's ask is the person's"
    );

    let trapped = Layer(Floored::Trapped {
        by: "prod-floor".into(),
        why: "the layer timed out".into(),
    });
    let (g, asks) = gate(crate::mode::Mode::ALWAYS_ASK);
    let mut g = g.with_floor_hook(Arc::new(trapped));
    let d = g.admit_own(&kill(&json!({"job": "j65"})));
    assert!(matches!(d, GateDecision::Refuse { .. }), "{d:?}");
    assert_eq!(asks.load(Ordering::Relaxed), 0);
}

/// A ledger in memory: enough of one to keep a person's No and read it back.
#[derive(Default)]
struct Rows(Mutex<Vec<crate::grant_ledger::Stored>>);

impl crate::grant_ledger::GrantLedger for Rows {
    fn keep(
        &self,
        scope: &crate::grant_ledger::Scope,
        kept: &crate::grant_ledger::Kept,
        _why: &str,
        by: &str,
    ) -> Result<(), String> {
        let mut rows = self.0.lock().unwrap();
        let id = rows.len() as i64 + 1;
        rows.push(crate::grant_ledger::Stored {
            id,
            scope: scope.clone(),
            kept: kept.clone(),
            why: String::new(),
            by: by.into(),
        });
        Ok(())
    }

    fn load(
        &self,
        scope: &crate::grant_ledger::Scope,
    ) -> Result<Vec<crate::grant_ledger::Stored>, String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|r| &r.scope == scope)
            .cloned()
            .collect())
    }

    fn clear(&self, _scope: &crate::grant_ledger::Scope, _kind: &str) -> Result<usize, String> {
        Ok(0)
    }

    fn generation(&self) -> Result<String, String> {
        Ok(self.0.lock().unwrap().len().to_string())
    }
}

/// The operator's No to this very action outlives the ruling: where a person's No is kept, the
/// kill of the job they refused is refused again with no card, as any denied action is. Kept only
/// for a call they may approve, which a floor makes this one - layer A reads a command-less call
/// as a read, and a read's No is not kept.
#[test]
fn the_operators_no_to_this_very_action_still_refuses_it() {
    struct Approvable;
    impl FloorHook for Approvable {
        fn floor(&self, _action: &letibot_plugin::adjudicate::Action) -> Floored {
            Floored::Raised {
                intents: vec!["execute_code".into()],
                floor: letibot_plugin::adjudicate::Floor::MayApprove,
                by: "prod-floor".into(),
            }
        }
    }
    let c = Arc::new(AtomicUsize::new(0));
    let n = c.clone();
    let person = AskAdjudicator::new("human:op", move |req: &AdjudicationRequest| {
        n.fetch_add(1, Ordering::Relaxed);
        req.options
            .iter()
            .find(|o| !o.kind.admits())
            .map(|o| AdjudicationDecision::selected(req, &o.id, "human:op", "not this one"))
    });
    let mut g = AdjudicatedGate::new(Box::new(person))
        .with_identity("s-main", "agent")
        .with_mode(crate::mode::Mode::ALWAYS_ASK)
        .with_surroundings(pinned())
        .with_tree_root("s-tree-root")
        .with_grant_ledger(Arc::new(Rows::default()), None)
        .with_floor_hook(Arc::new(Approvable));

    // Asked through the ordinary door - a handle that was not the session's then - and refused.
    let d = g.admit(&kill(&json!({"job": "j65"})));
    assert!(matches!(d, GateDecision::Refuse { .. }), "{d:?}");
    assert_eq!(c.load(Ordering::Relaxed), 1);
    assert_eq!(
        g.log[0].request.tier,
        Tier::MayApprove,
        "the shape a person's No is kept in"
    );

    let d = g.admit_own(&kill(&json!({"job": "j65"})));
    match d {
        GateDecision::Refuse { outcome, tell } => {
            assert!(matches!(outcome, ToolOutcome::Denied { .. }), "{outcome:?}");
            assert!(tell.contains("the operator denied this action"), "{tell}");
        }
        other => panic!("their No stands: {other:?}"),
    }
    assert_eq!(c.load(Ordering::Relaxed), 1, "and nobody was asked again");

    // Another job is another action: the ruling holds for it.
    assert!(matches!(
        g.admit_own(&kill(&json!({"job": "j66"}))),
        GateDecision::Admit
    ));
}

/// The breaker stops a loop of refused calls. A kill of the session's own job is not one, so an
/// open breaker does not refuse it - and admitting it does not close the breaker either.
#[test]
fn an_open_breaker_neither_stops_a_kill_of_the_sessions_own_job_nor_is_closed_by_it() {
    let n = Arc::new(AtomicUsize::new(0));
    let c = n.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:op",
        move |req: &AdjudicationRequest| {
            c.fetch_add(1, Ordering::Relaxed);
            req.options
                .iter()
                .find(|o| !o.kind.admits())
                .map(|o| AdjudicationDecision::selected(req, &o.id, "human:op", "no"))
        },
    )))
    .with_mode(crate::mode::Mode::ALWAYS_ASK)
    .with_surroundings(pinned())
    .with_trail_source(|_| crate::authorise::AuthorisationTrail::from_messages(vec![], 1));

    // Three kills of what the session did not start, refused: the breaker opens.
    for handle in ["s-other-1", "s-other-2", "s-other-3"] {
        assert!(matches!(
            g.admit(&kill(&json!({"job": handle}))),
            GateDecision::Refuse { .. }
        ));
    }
    assert_eq!(n.load(Ordering::Relaxed), 3);

    // Its own job is admitted, with nobody asked and the breaker left as it was.
    assert!(matches!(
        g.admit_own(&kill(&json!({"job": "j65"}))),
        GateDecision::Admit
    ));
    assert_eq!(n.load(Ordering::Relaxed), 3);
    match g.admit(&kill(&json!({"job": "s-other-4"}))) {
        GateDecision::Refuse {
            outcome: ToolOutcome::NotRun { why },
            ..
        } => assert!(why.contains("circuit breaker is open"), "{why}"),
        other => panic!("the breaker is still open: {other:?}"),
    }
    assert_eq!(
        n.load(Ordering::Relaxed),
        3,
        "an open breaker consults nobody"
    );
}

/// A panic inside the decision must not leave the fact set: the next ordinary call would then be
/// read as the session's own and admitted with no card, which is the fail-open direction.
#[test]
fn a_panicking_decision_does_not_leave_the_next_call_read_as_the_sessions_own() {
    struct Boom;
    impl Adjudicator for Boom {
        fn decide(&self, _req: &AdjudicationRequest) -> AdjudicationDecision {
            panic!("the adjudicator's process died")
        }
        fn describe(&self) -> String {
            "boom".into()
        }
    }
    /// A floor layer whose guest traps once - a panic before the ladder's own arms - and answers
    /// nothing after.
    struct TrapsOnce(std::sync::atomic::AtomicBool);
    impl FloorHook for TrapsOnce {
        fn floor(&self, _action: &letibot_plugin::adjudicate::Action) -> Floored {
            if !self.0.swap(true, Ordering::Relaxed) {
                panic!("the layer's guest trapped")
            }
            Floored::Pass
        }
    }
    let mut g = AdjudicatedGate::new(Box::new(Boom))
        .with_mode(crate::mode::Mode::ALWAYS_ASK)
        .with_surroundings(pinned())
        .with_floor_hook(Arc::new(TrapsOnce(std::sync::atomic::AtomicBool::new(
            false,
        ))));
    let args = json!({"job": "j65"});
    let unwound =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.admit_own(&kill(&args))));
    assert!(
        unwound.is_err(),
        "the panic is the caller's to answer, not swallowed"
    );
    // The fact is gone: the ordinary door goes down the ladder and reaches the adjudicator,
    // which panics again - where a leftover fact would have admitted the call before it.
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.admit(&kill(&args))));
    assert!(
        unwound.is_err(),
        "an ordinary call reached the adjudicator, so it was not admitted as the session's own"
    );
}
