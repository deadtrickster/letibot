//! R416: a point that admits everything asks nobody, whatever the class of the call. The card
//! this is filed for was "asks every time: it runs code the agent wrote, and this host has no
//! boundary" - a venv python outside the worktree, put to the seat before every suite run, in a
//! session the operator had put at allow-all. The rule (operator, twice): allow-all is literal.

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// An adjudicator that counts the cards it was shown. "It asked" is the whole of what a
/// still-asks test can prove, and an admitted call must leave this at zero.
#[derive(Clone, Default)]
struct Counted(Arc<AtomicUsize>);

impl Adjudicator for Counted {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        self.0.fetch_add(1, Ordering::SeqCst);
        AdjudicationDecision::selected(req, "allow_once", "human:test", "because")
    }
    fn describe(&self) -> String {
        "human:test".into()
    }
}

fn gate(mode: crate::mode::Mode, asked: Counted) -> AdjudicatedGate {
    AdjudicatedGate::new(Box::new(asked))
        .with_identity("s-r416", "agent")
        .with_mode(mode)
        .with_boundary(None, None)
        .with_surroundings(pinned())
}

fn last_by(g: &AdjudicatedGate) -> String {
    g.log
        .last()
        .map(|r| r.decision.by.clone())
        .unwrap_or_default()
}

/// The call of the report: a venv outside the worktree running the project's tests. A program
/// outside the system roots is the project's own code, and on a host with no boundary that is
/// the `runs_project_code_unconfined` class - which the mode outranks.
const VENV_PYTEST: &str =
    "/build/tmp/cachetier/venv/bin/python -m pytest /build/tmp/cachetier/tests/test_cache.py";
/// A delete whose target sits outside the workspace: `destruction_outside_the_project`, the
/// always-ask list, and ordinary work for a point that admits everything.
const RM_TARGET: &str = "rm -rf /build/tmp/cachetier/target";
/// `privilege_escalation`: the one list entry the point's own boundary cannot take off any
/// other mode. At allow-all it goes through too - the operator said so about this box.
const SUDO: &str = "sudo systemctl daemon-reload";

#[test]
fn allow_all_raises_no_card_for_the_projects_own_code() {
    for mode in [
        crate::mode::Mode::ALLOW_ALL,
        crate::mode::Mode::ALLOW_ALL_HERE,
    ] {
        for command in [VENV_PYTEST, RM_TARGET, SUDO] {
            for exec_follows_mode in [false, true] {
                let asked = Counted::default();
                let mut g = gate(mode, asked.clone()).with_exec_follows_mode(exec_follows_mode);
                let d = g.admit(&bash(&json!({ "command": command })));
                assert_eq!(
                    d,
                    GateDecision::Admit,
                    "`{command}` at `{mode_name}`",
                    mode_name = mode.name
                );
                assert_eq!(
                    asked.0.load(Ordering::SeqCst),
                    0,
                    "`{command}` at `{mode_name}` (exec follows mode: {exec_follows_mode}) \
                     put a card to a person - allow-all asks nobody",
                    mode_name = mode.name
                );
                assert_eq!(
                    last_by(&g),
                    "gate:mode",
                    "`{command}` at `{mode_name}`",
                    mode_name = mode.name
                );
            }
        }
    }
}

/// The same three calls at the other points keep today's answer: `automode` and
/// `writes-allowed` put each of them to a person, which is what makes the test above about
/// allow-all and not about a gate that stopped asking for everyone.
#[test]
fn the_other_points_keep_asking_for_the_same_calls() {
    for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::WRITES_ALLOWED] {
        for command in [VENV_PYTEST, RM_TARGET, SUDO] {
            let asked = Counted::default();
            let mut g = gate(mode, asked.clone());
            g.admit(&bash(&json!({ "command": command })));
            assert_eq!(
                asked.0.load(Ordering::SeqCst),
                1,
                "`{command}` at `{mode_name}` stopped asking - only allow-all is allowed to",
                mode_name = mode.name
            );
        }
    }
}

/// A review-queue seat's limits narrow every point that can still ask; at a point that admits
/// everything there is no card left to narrow, and the seat ran the project's own tests behind
/// one anyway (R416, "whatever the class").
#[test]
fn a_reviewers_limits_do_not_outrank_a_point_that_admits_everything() {
    for mode in [
        crate::mode::Mode::ALLOW_ALL,
        crate::mode::Mode::ALLOW_ALL_HERE,
    ] {
        let asked = Counted::default();
        let mut g = gate(mode, asked.clone())
            .with_reviewer_limits(true)
            .with_exec_follows_mode(false);
        assert_eq!(
            g.admit(&bash(&json!({ "command": VENV_PYTEST }))),
            GateDecision::Admit,
            "a reviewer at `{}` must run the project's own code unasked",
            mode.name
        );
        assert_eq!(asked.0.load(Ordering::SeqCst), 0, "a card was raised");
    }
    // And the limits still hold where they held: a reviewer at `writes-allowed` running a venv
    // outside its clone asks, exactly as before this file existed.
    let asked = Counted::default();
    let mut g = gate(crate::mode::Mode::WRITES_ALLOWED, asked.clone())
        .with_reviewer_limits(true)
        .with_exec_follows_mode(false);
    g.admit(&bash(&json!({ "command": VENV_PYTEST })));
    assert_eq!(
        asked.0.load(Ordering::SeqCst),
        1,
        "a reviewer at `writes-allowed` stopped asking"
    );
}

/// The spawn-widening card is an ask too (R416, "whatever the class"): at a point that admits
/// everything the child inherits the point and the parent's word already covers what the wider
/// perimeter would let it do. A narrower point still puts the widening to a person.
#[test]
fn a_spawn_widening_asks_nothing_at_a_point_that_admits_everything() {
    use crate::exec::perimeter::{PerimeterAsk, PerimeterGrant, WidenItem};
    use crate::runtime::Gate;
    let ask = || PerimeterAsk {
        parent: "coding".into(),
        child: "s-child".into(),
        items: vec![WidenItem::of("/w/data".into(), false)],
        because: Some("it reads the fixtures there".into()),
    };
    for mode in [
        crate::mode::Mode::ALLOW_ALL,
        crate::mode::Mode::ALLOW_ALL_HERE,
    ] {
        let asked = Counted::default();
        let mut g = gate(mode, asked.clone());
        assert!(
            matches!(g.grant_perimeter(&ask()), PerimeterGrant::Granted),
            "a widening was not granted at `{}`",
            mode.name
        );
        assert_eq!(
            asked.0.load(Ordering::SeqCst),
            0,
            "a card was raised for a widening at `{}`",
            mode.name
        );
    }
    let asked = Counted::default();
    let mut g = gate(crate::mode::Mode::WRITES_ALLOWED, asked.clone());
    assert!(matches!(g.grant_perimeter(&ask()), PerimeterGrant::Granted));
    assert_eq!(
        asked.0.load(Ordering::SeqCst),
        1,
        "a widening at a narrower point stopped being a card"
    );
}

/// `credential_use` is on the always-ask list, and allow-all admits that list including the box's
/// own fleet ssh keys. The key path under `.config/letibot` is a secret store, so only the mode can
/// decide it; a view ask for that path settles by the mode too rather than raising a credential card.
#[test]
fn allow_all_admits_credential_use_for_the_boxes_own_ssh_keys() {
    use crate::runtime::Gate;
    use crate::view::{ViewAccess, ViewGrants};
    for mode in [
        crate::mode::Mode::ALLOW_ALL,
        crate::mode::Mode::ALLOW_ALL_HERE,
    ] {
        for command in [
            "ssh -o BatchMode=yes lubuntu1 true",
            "ssh -i ~/.config/letibot/keys/lubuntu1 lubuntu1 true",
            "ssh -i /home/dead/.config/letibot/keys/lubuntu1 lubuntu1 true",
            "ssh -o IdentityFile=~/.config/letibot/keys/lubuntu1 lubuntu1 true",
            "ssh -o BatchMode=yes -o ConnectTimeout=1 192.0.2.1 true",
            "rsync -e \"ssh -i ~/.config/letibot/keys/lubuntu1\" a lab2x1:/tmp/",
        ] {
            let asked = Counted::default();
            let mut g = gate(mode, asked.clone());
            let d = g.admit(&bash(&json!({ "command": command })));
            assert_eq!(d, GateDecision::Admit, "`{command}` at `{}`", mode.name);
            assert_eq!(
                asked.0.load(Ordering::SeqCst),
                0,
                "`{command}` at `{}` raised a card",
                mode.name
            );
            assert_eq!(last_by(&g), "gate:mode", "`{command}` at `{}`", mode.name);
        }
    }
    let asked = Counted::default();
    let mut g = gate(crate::mode::Mode::ALLOW_ALL_HERE, asked.clone())
        .with_view_grants(Arc::new(ViewGrants::new()));
    assert_eq!(
        g.grant_view(
            std::path::Path::new("/home/dead/.config/letibot/keys/lubuntu1"),
            "bash",
            ViewAccess::Read
        ),
        crate::runtime::ViewGrant::Granted { writable: false },
        "the key path is bound by allow-all, not asked about"
    );
    assert_eq!(asked.0.load(Ordering::SeqCst), 0, "a view card was raised");
}
