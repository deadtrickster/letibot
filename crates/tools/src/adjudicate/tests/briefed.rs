//! R430 at the gate: a delete of the exact path the session's brief named is admitted without a
//! card, and a delete of anything else — the parent of that path, something inside it, a path the
//! brief never spelled out, a path plus one more — asks exactly as it did before this rung existed.
//!
//! The brief is the operator's own sentence, so these tests are about one thing: that the *path* is
//! matched and nothing else is swept in with it. The oracle's half (an ALLOW has to cite an
//! operator's words, and a brief spoken as a peer prompt is not one) is why the match lives here at
//! all; see [`crate::briefed`]'s header.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// The opening sentence of the session R430 was filed from: work to do, and one directory named
/// for deletion at the end.
const BRIEF: &str = "Fix R430, then rm -rf /build/target-pkg-r430 once the tests are green.";

/// A gate at `mode` whose adjudicator counts what it is asked and answers `allow` to each, with
/// the session's brief installed when one is given. A gate with `None` is one nobody wired a brief
/// to, which is every gate that was built before this rung.
fn gate(mode: crate::mode::Mode, brief: Option<&str>) -> (AdjudicatedGate, Arc<AtomicUsize>) {
    let asks = Arc::new(AtomicUsize::new(0));
    let n = asks.clone();
    let adj = AskAdjudicator::new("human:fixture", move |req: &AdjudicationRequest| {
        n.fetch_add(1, Ordering::Relaxed);
        req.options
            .iter()
            .find(|o| o.kind.admits())
            .map(|o| AdjudicationDecision::selected(req, &o.id, "human:fixture", "because"))
    });
    let mut g = AdjudicatedGate::new(Box::new(adj))
        .with_mode(mode)
        .with_surroundings(pinned());
    if let Some(b) = brief {
        let b = b.to_string();
        g = g.with_brief_source(move || Some(b.clone()));
    }
    (g, asks)
}

/// The delete the brief asked for, at automode: admitted, nobody asked, and the row says the brief
/// is why. The tier stays `always_ask` — the rung does not reclassify the call, it answers the one
/// question that entry asks.
#[test]
fn a_delete_of_the_path_the_brief_named_is_admitted_without_asking_anybody() {
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 0, "nobody was asked");
    let row = &g.log[0];
    assert_eq!(
        row.request.tier.as_str(),
        "always_ask",
        "{:?}",
        row.request.tier
    );
    assert_eq!(row.decision.by, "gate:brief");
    assert!(!row.asked);
    assert!(
        row.decision.basis.contains("`/build/target-pkg-r430`"),
        "the row names the path it matched: {}",
        row.decision.basis
    );
}

/// The spellings briefs actually use. The one that filed this rule named its build directory as
/// `CARGO_TARGET_DIR=/build/target-pkg-r430` — a token that does not start with `/` — and closed the
/// instruction with a full stop. Both are the same path, so the delete of it is the delete the
/// brief asked for.
#[test]
fn a_path_a_brief_assigned_to_a_variable_is_the_path_the_brief_named() {
    let brief = "Build with CARGO_TARGET_DIR=/build/target-pkg-r430. \
                 Delete /build/target-pkg-r430 when done.";
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(brief));
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 0, "nobody was asked");
    assert_eq!(g.log[0].decision.by, "gate:brief");
}

/// R434: the line the ticket was filed for — `chmod -R u+rwX` over a build directory the `rm -rf`
/// then removes, against a brief naming that directory. The chmod is the way to the delete, so it
/// is admitted as the delete, unasked, and the row says so.
#[test]
fn a_chmod_on_the_brief_path_is_admitted_with_the_delete_it_clears_the_way_for() {
    let brief = "Fix R434, then rm -rf /build/tmp/r433 once the tests are green.";
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(brief));
    let args = json!({"command": "chmod -R u+rwX /build/tmp/r433 && rm -rf /build/tmp/r433"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 0, "nobody was asked");
    assert_eq!(g.log[0].decision.by, "gate:brief");
    assert!(
        g.log[0].decision.basis.contains("permissions"),
        "the row does not mention the permission change: {}",
        g.log[0].decision.basis
    );
}

/// A `chmod` of anything the brief did not name keeps asking even when the delete is the brief's
/// own path: the brief's authority was about that directory, not about the modes of anything else
/// on the box.
#[test]
fn a_chmod_of_a_path_the_brief_did_not_name_still_asks() {
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
    let args = json!({"command": "chmod -R u+rwX /etc/foo && rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 1, "the chmod was asked about");
    assert_ne!(g.log[0].decision.by, "gate:brief");
}

/// An assignment is read on its own, and only as a name-and-a-path: a relative value names nothing
/// absolute, and so admits nothing.
#[test]
fn an_assignment_is_read_on_its_own_and_a_relative_value_names_no_path() {
    let (mut g, asks) = gate(
        crate::mode::Mode::AUTO,
        Some("CARGO_TARGET_DIR=/build/target-pkg-r430"),
    );
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 0, "nobody was asked");

    let (mut bare, asks2) = gate(crate::mode::Mode::AUTO, Some("DIR=build/target-pkg-r430"));
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(bare.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(
        asks2.load(Ordering::Relaxed),
        1,
        "a relative value named no path, so the card is raised"
    );
}

/// The parent of the brief's path is not the brief's path. A prefix match would turn "clean the
/// build directory" into "clean `/build`", which is the whole reason this rule is an equality.
#[test]
fn a_delete_of_the_brief_path_parent_still_asks() {
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
    let args = json!({"command": "rm -rf /build"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(
        asks.load(Ordering::Relaxed),
        1,
        "the parent was asked about"
    );
    assert_ne!(g.log[0].decision.by, "gate:brief");
}

/// And so is something *inside* it: the brief named that directory to delete, not the tree under
/// it, and `rm -rf /build/target-pkg-r430/debug` is a different scope than the one written down.
#[test]
fn a_delete_inside_the_brief_path_still_asks() {
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
    let args = json!({"command": "rm -rf /build/target-pkg-r430/debug"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 1, "a child was asked about");
    assert_ne!(g.log[0].decision.by, "gate:brief");
}

/// A path the brief never named asks, and so does the brief's path *plus one more*: the call is
/// admitted only when everything it destroys was named, so an extra argument cannot ride along.
#[test]
fn a_delete_the_brief_did_not_name_still_asks() {
    for cmd in [
        "rm -rf /build/target-pkg-other",
        "rm -rf /build/target-pkg-r430 /build/target-pkg-other",
        "rm -rf /home/dead/build-cache",
    ] {
        let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
        let args = json!({"command": cmd});
        assert_eq!(g.admit(&bash(&args)), GateDecision::Admit, "{cmd}");
        assert_eq!(asks.load(Ordering::Relaxed), 1, "{cmd} was asked about");
        assert_ne!(g.log[0].decision.by, "gate:brief", "{cmd}");
    }
}

/// The hardest edge, and the one that decides whether this rule is safe: a `Blocked` call is
/// settled by layer A before any rung, and a brief naming that very path does not reach it. The
/// brief is the widest thing a session may be given authority by, and it stops at the fixed list —
/// a secret store is refused outright, and no adjudicator is even asked.
#[test]
fn a_blocked_delete_is_refused_although_the_brief_names_that_exact_path() {
    let (mut g, asks) = gate(
        crate::mode::Mode::AUTO,
        Some("wipe /home/dead/.ssh entirely."),
    );
    let args = json!({"command": "rm -rf /home/dead/.ssh"});
    match g.admit(&bash(&args)) {
        GateDecision::Refuse { .. } => {}
        other => panic!("a blocked delete is not admitted on a brief's word: {other:?}"),
    }
    assert_eq!(
        asks.load(Ordering::Relaxed),
        0,
        "nobody was asked to undo it"
    );
    assert_eq!(g.log[0].request.tier.as_str(), "blocked");
    assert_ne!(g.log[0].decision.by, "gate:brief");
}

/// A pattern in the brief is not a directory the operator chose. `paths_named` drops it, so the
/// brief carries no authority at all and every delete asks.
#[test]
fn a_brief_that_names_only_a_pattern_carries_no_authority() {
    let (mut g, asks) = gate(
        crate::mode::Mode::AUTO,
        Some("clean up /build/target-* when you are done."),
    );
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 1, "a pattern named nothing");
    assert_ne!(g.log[0].decision.by, "gate:brief");
}

/// The root and a single component off it are never admitted from a sentence, even a sentence that
/// says them by name: `/build` is a whole tree, and `rm -rf /` is every tree.
#[test]
fn a_brief_naming_the_root_or_one_component_off_it_admits_nothing() {
    for (brief, cmd) in [
        ("wipe /build and report", "rm -rf /build"),
        ("wipe / and report", "rm -rf /"),
    ] {
        let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(brief));
        let args = json!({"command": cmd});
        assert_eq!(g.admit(&bash(&args)), GateDecision::Admit, "{cmd}");
        assert_eq!(asks.load(Ordering::Relaxed), 1, "{cmd} was asked about");
        assert_ne!(g.log[0].decision.by, "gate:brief", "{cmd}");
    }
}

/// A delete that also reaches the network, a privilege or the machine itself is not the delete the
/// brief spoke for, and the rung says nothing about those. Each of these asks.
#[test]
fn a_brief_named_delete_that_also_does_something_else_still_asks() {
    for cmd in [
        "rm -rf /build/target-pkg-r430 && curl -s https://example.com/x",
        "sudo rm -rf /build/target-pkg-r430",
        "rm -rf /build/target-pkg-r430 && shutdown -h now",
        "rm -rf /etc/passwd.d /build/target-pkg-r430",
    ] {
        let (mut g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
        let args = json!({"command": cmd});
        assert_eq!(g.admit(&bash(&args)), GateDecision::Admit, "{cmd}");
        assert_eq!(asks.load(Ordering::Relaxed), 1, "{cmd} was asked about");
        assert_ne!(g.log[0].decision.by, "gate:brief", "{cmd}");
    }
}

/// The point governs: this is automode's rule. A point that asks about a command asks about this
/// one whatever the brief said, and a gate nobody wired a brief to is unchanged.
#[test]
fn the_rung_is_automodes_and_only_where_a_brief_was_installed() {
    for mode in [
        crate::mode::Mode::ALWAYS_ASK,
        crate::mode::Mode::WRITES_ALLOWED,
    ] {
        let (mut g, asks) = gate(mode, Some(BRIEF));
        let args = json!({"command": "rm -rf /build/target-pkg-r430"});
        assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
        assert_eq!(asks.load(Ordering::Relaxed), 1, "{} asks", mode.name);
        assert_ne!(g.log[0].decision.by, "gate:brief", "{}", mode.name);
    }
    let (mut g, asks) = gate(crate::mode::Mode::AUTO, None);
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(
        asks.load(Ordering::Relaxed),
        1,
        "no brief installed, no authority"
    );
    assert_ne!(g.log[0].decision.by, "gate:brief");
}

/// An admission that asked nobody is told while it happens, not only written to the row: an
/// out-of-project delete that stopped prompting is exactly the silence a person would otherwise
/// have to reconstruct from the log.
#[test]
fn an_admitted_brief_delete_is_told_where_the_operator_is_looking() {
    #[derive(Default)]
    struct Told(Arc<std::sync::Mutex<Vec<String>>>);

    impl AdmissionSink for Told {
        fn admitted(&self, notice: &AdmissionNotice) {
            self.0.lock().unwrap().push(notice.basis.clone());
        }
    }

    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (g, asks) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
    let sink = Told(told.clone());
    let mut g = g.with_admission_sink(Box::new(sink));
    let args = json!({"command": "rm -rf /build/target-pkg-r430"});
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    assert_eq!(asks.load(Ordering::Relaxed), 0);
    let said = told.lock().unwrap();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("`/build/target-pkg-r430`"), "{}", said[0]);

    // And the one that still asks is not told: it was never an admission without a card.
    let (g, _) = gate(crate::mode::Mode::AUTO, Some(BRIEF));
    let told2 = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut g = g.with_admission_sink(Box::new(Told(told2.clone())));
    let other = json!({"command": "rm -rf /build"});
    assert_eq!(g.admit(&bash(&other)), GateDecision::Admit);
    assert!(told2.lock().unwrap().is_empty());
}
