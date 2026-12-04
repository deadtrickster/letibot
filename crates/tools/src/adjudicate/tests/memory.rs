//! The memory card's session grant: a grant covers a later ask no larger than what was granted
//! and no larger than what is free. Anything else asks again, which is what keeps one card from
//! standing for every future allocation.

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::exec::memory::{Machine, Meminfo, MemoryAsk, MemoryGrant};
use crate::runtime::Gate;

/// Answers every card with one option and counts the cards it was shown.
struct Answers {
    option: &'static str,
    asked: Arc<AtomicUsize>,
}

impl Adjudicator for Answers {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        self.asked.fetch_add(1, Ordering::SeqCst);
        AdjudicationDecision::selected(req, self.option, "operator", "test")
    }

    fn describe(&self) -> String {
        "the test's operator".into()
    }
}

const GIB: u64 = 1 << 30;

fn ask(bytes: Option<u64>, available: u64) -> MemoryAsk {
    MemoryAsk {
        command: "cargo test --workspace".into(),
        bytes,
        ceiling: Some(8 * GIB),
        machine: Machine::Here(Some(Meminfo {
            total: 128 * GIB,
            available,
            swap_free: 0,
        })),
    }
}

fn gate(option: &'static str) -> (AdjudicatedGate, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let g = AdjudicatedGate::new(Box::new(Answers {
        option,
        asked: asked.clone(),
    }));
    (g, asked)
}

#[test]
fn the_card_offers_the_session_and_says_it_is_bounded() {
    let opts = memory_grant_options();
    let session = opts
        .iter()
        .find(|o| o.id == "grant_memory_session")
        .expect("the session option is on the card");
    assert_eq!(session.kind, OptionKind::AllowSession);
    assert!(session.label.contains("up to this"), "{}", session.label);
    assert!(opts.iter().any(|o| o.id == "grant_memory"));
    assert!(opts.iter().any(|o| o.id == "deny"));
}

#[test]
fn a_session_grant_covers_a_later_ask_no_larger_and_no_larger_than_what_is_free() {
    let (mut g, asked) = gate("grant_memory_session");
    assert!(matches!(
        g.grant_memory(&ask(Some(16 * GIB), 60 * GIB)),
        MemoryGrant::Granted
    ));
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the first ask is a card");

    assert!(matches!(
        g.grant_memory(&ask(Some(12 * GIB), 60 * GIB)),
        MemoryGrant::Granted
    ));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "covered by the session grant"
    );

    g.grant_memory(&ask(Some(20 * GIB), 60 * GIB));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "above the grant asks again"
    );

    g.grant_memory(&ask(Some(16 * GIB), 10 * GIB));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "more than is free asks again"
    );

    // Uncapped is never covered by a sized grant.
    g.grant_memory(&ask(None, 60 * GIB));
    assert_eq!(asked.load(Ordering::SeqCst), 4, "uncapped asks");
}

#[test]
fn a_once_grant_covers_nothing_after_it_and_a_mode_change_drops_the_session_grant() {
    let (mut g, asked) = gate("grant_memory");
    g.grant_memory(&ask(Some(16 * GIB), 60 * GIB));
    g.grant_memory(&ask(Some(GIB), 60 * GIB));
    assert_eq!(asked.load(Ordering::SeqCst), 2, "once is once");

    let (mut g, asked) = gate("grant_memory_session");
    g.grant_memory(&ask(Some(16 * GIB), 60 * GIB));
    g.set_mode(crate::mode::Mode::ALWAYS_ASK).expect("a mode");
    g.grant_memory(&ask(Some(GIB), 60 * GIB));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "a mode change clears session grants, this one with them"
    );
}

/// R416: the memory card is an ask, and a point that admits everything asks nobody. The cap the
/// call named stands even beyond what is free - the operator's word about this box is already the
/// answer the card would have asked for.
#[test]
fn a_point_that_admits_everything_is_never_shown_the_memory_card() {
    for mode in [
        crate::mode::Mode::ALLOW_ALL,
        crate::mode::Mode::ALLOW_ALL_HERE,
    ] {
        let asked = Arc::new(AtomicUsize::new(0));
        let mut g = AdjudicatedGate::new(Box::new(Answers {
            option: "grant_memory",
            asked: asked.clone(),
        }))
        .with_mode(mode);
        assert!(
            matches!(
                g.grant_memory(&ask(Some(16 * GIB), 10 * GIB)),
                MemoryGrant::Granted
            ),
            "`{}` did not let the cap stand",
            mode.name
        );
        assert_eq!(
            asked.load(Ordering::SeqCst),
            0,
            "`{}` put a memory card to a person",
            mode.name
        );
    }
}
