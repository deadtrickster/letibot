//! The memory card's session grant: a grant of N covers every later ask up to N from that session,
//! for as long as the session lasts. Anything larger asks again, which is what keeps one card from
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
fn a_session_grant_covers_a_later_ask_no_larger_than_the_grant() {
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

    // Uncapped is never covered by a sized grant.
    g.grant_memory(&ask(None, 60 * GIB));
    assert_eq!(asked.load(Ordering::SeqCst), 3, "uncapped asks");
}

/// R419, the report: 64 GiB granted at 22:49 with 40.8 GiB free, and the same command asked for
/// 64 GiB again two minutes later and got a new card. A cap bounds the command and reserves
/// nothing, and the amount worth granting is regularly larger than what happens to be free, so
/// holding the grant against `MemAvailable` made it cover nothing - the grant could not even cover
/// the ask it was given for.
#[test]
fn a_session_grant_covers_the_same_ask_while_the_box_has_less_than_that_free() {
    let (mut g, asked) = gate("grant_memory_session");
    assert!(
        matches!(
            g.grant_memory(&ask(Some(64 * GIB), 40 * GIB)),
            MemoryGrant::Granted
        ),
        "the first ask is answered by the operator"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // The first run is still up and holding memory: what is free has fallen, the grant has not.
    for available in [20 * GIB, 8 * GIB, GIB] {
        assert!(
            matches!(
                g.grant_memory(&ask(Some(64 * GIB), available)),
                MemoryGrant::Granted
            ),
            "{available} free did not take the grant away",
        );
    }
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "no second card for what the operator already granted"
    );

    // The grant is still a bound: above it a person is asked, as before.
    g.grant_memory(&ask(Some(96 * GIB), 100 * GIB));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "above the grant asks again"
    );
}

/// The grant is kept in the ledger, and every ask reads the ledger again first: what covers the
/// next call must be the row, not the field this gate set for itself. A second gate over the same
/// rows never saw the card and is covered by the row alone - which is also how a restart, and a
/// revoke another daemon made, reach the number.
#[test]
fn a_session_grant_survives_a_reload_of_the_ledger() {
    let rows = Arc::new(Rows::default());
    let asked = Arc::new(AtomicUsize::new(0));
    let mut g = AdjudicatedGate::new(Box::new(Answers {
        option: "grant_memory_session",
        asked: asked.clone(),
    }))
    .with_grant_ledger(rows.clone(), None);

    assert!(matches!(
        g.grant_memory(&ask(Some(64 * GIB), 40 * GIB)),
        MemoryGrant::Granted
    ));
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the first ask is a card");

    assert!(matches!(
        g.grant_memory(&ask(Some(64 * GIB), 8 * GIB)),
        MemoryGrant::Granted
    ));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "the ask after the keep reloads the ledger and is still covered"
    );

    let fresh = Arc::new(AtomicUsize::new(0));
    let mut g2 = AdjudicatedGate::new(Box::new(Answers {
        option: "grant_memory_session",
        asked: fresh.clone(),
    }))
    .with_grant_ledger(rows, None);
    assert!(
        matches!(
            g2.grant_memory(&ask(Some(64 * GIB), 8 * GIB)),
            MemoryGrant::Granted
        ),
        "a gate that never saw the card reads the row"
    );
    assert_eq!(fresh.load(Ordering::SeqCst), 0, "covered, so no card");
}

/// A session granted on one box and placed on a smaller one is asked about the other machine's
/// memory, and a person's word about this box does not reach it: a cap that machine could never
/// hold is refused with its numbers, not put to a person who could only be asked to approve a
/// cap that cannot be given. This is the one place free memory still answers for a covered ask.
#[test]
fn a_grant_covers_nothing_the_machine_cannot_hold_and_says_so_without_a_card() {
    let (mut g, asked) = gate("grant_memory_session");
    g.grant_memory(&ask(Some(64 * GIB), 100 * GIB));
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    let small = MemoryAsk {
        command: "cargo test --workspace".into(),
        bytes: Some(64 * GIB),
        ceiling: Some(GIB),
        machine: Machine::There {
            host: "lubuntu3".into(),
            mem: Some(Meminfo {
                total: 8 * GIB,
                available: 6 * GIB,
                swap_free: 2 * GIB,
            }),
        },
    };
    match g.grant_memory(&small) {
        MemoryGrant::DoesNotFit(why) => {
            assert!(why.contains("64 GiB"), "{why}");
            assert!(why.contains("lubuntu3"), "{why} must name the machine");
            assert!(why.contains("10 GiB"), "{why} must name what it could hold");
        }
        other => panic!("expected the refusal that names the machine, got {other:?}"),
    }
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "no card is posed for a cap that cannot exist there"
    );

    // What that box could hold is covered, and asks nobody.
    let fits = MemoryAsk {
        bytes: Some(4 * GIB),
        ..small
    };
    assert!(
        matches!(g.grant_memory(&fits), MemoryGrant::Granted),
        "4 GiB fits on an 8 GiB box with swap"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

/// A ledger in memory: enough of one to keep a grant and read it back.
#[derive(Default)]
struct Rows(std::sync::Mutex<Vec<crate::grant_ledger::Stored>>);

impl crate::grant_ledger::GrantLedger for Rows {
    fn keep(
        &self,
        scope: &crate::grant_ledger::Scope,
        kept: &crate::grant_ledger::Kept,
        why: &str,
        by: &str,
    ) -> Result<(), String> {
        let mut rows = self.0.lock().unwrap();
        if let Some(existing) = rows
            .iter_mut()
            .find(|r| r.scope == *scope && r.kept.kind() == kept.kind())
        {
            existing.kept = kept.clone();
            return Ok(());
        }
        let id = rows.len() as i64 + 1;
        rows.push(crate::grant_ledger::Stored {
            id,
            scope: scope.clone(),
            kept: kept.clone(),
            why: why.into(),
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

    fn clear(&self, scope: &crate::grant_ledger::Scope, kind: &str) -> Result<usize, String> {
        let mut rows = self.0.lock().unwrap();
        let before = rows.len();
        rows.retain(|r| !(r.scope == *scope && r.kept.kind() == kind));
        Ok(before - rows.len())
    }

    fn generation(&self) -> Result<String, String> {
        Ok(self.0.lock().unwrap().len().to_string())
    }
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
