//! Surfacing denials to the operator, and the breaker that stops the asking.

use super::*;

#[test]
fn every_denial_reaches_the_operator_with_the_grant_path_attached() {
    // A refusal taken on the operator's behalf is news while the work is happening, and it has
    // to say what they can do about it.
    let sink = std::sync::Arc::new(crate::authorise::RecordingDenialSink::with_heads(1));
    struct Shared(std::sync::Arc<crate::authorise::RecordingDenialSink>);
    impl crate::authorise::DenialSink for Shared {
        fn denied(&self, n: &crate::authorise::DenialNotice) -> crate::authorise::Reach {
            self.0.denied(n)
        }
    }
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_denial_sink(Box::new(Shared(sink.clone())));
    // Outside `/w` on purpose: this session's own worktree is admitted by automode's ownership
    // screen without a card, and the subject here is what a REFUSAL reaches.
    let args = json!({"command": "/bin/rm /home/dead/x.rs"});
    assert!(matches!(g.admit(&bash(&args)), GateDecision::Refuse { .. }));
    assert_eq!(sink.len(), 1);
    let n = sink.last().unwrap();
    assert_eq!(n.outcome, "not_run");
    assert!(n.grant.contains("grant"), "{}", n.grant);
    assert!(n.grant.contains("Nothing was executed"), "{}", n.grant);
    assert!(n.headline().starts_with("REFUSED bash"));
}

#[test]
fn a_refusal_claims_the_operator_was_told_only_when_a_head_was_reached() {
    // "A prompt was emitted" is not "a person saw it". The sink answers how many heads the
    // notice reached, and that count is the only evidence the refusal is allowed to speak from.
    struct Heads(usize);
    impl crate::authorise::DenialSink for Heads {
        fn denied(&self, _n: &crate::authorise::DenialNotice) -> crate::authorise::Reach {
            if self.0 > 0 {
                crate::authorise::Reach::OnScreen
            } else {
                crate::authorise::Reach::Nobody
            }
        }
    }
    let args = json!({"command": "/bin/rm /home/dead/x.rs"});

    // Nothing attached: the decision is in the record and on nobody's screen.
    let mut unwatched = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_denial_sink(Box::new(Heads(0)));
    match unwatched.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(!tell.contains("The operator has been told"), "{tell}");
            assert!(tell.contains("Nobody has been told"), "{tell}");
            assert!(tell.contains("no operator screen is attached"), "{tell}");
        }
        other => panic!("{other:?}"),
    }

    // A head was attached when it was raised, so it is on that screen.
    let mut watched = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_denial_sink(Box::new(Heads(2)));
    match watched.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(tell.contains("The operator has been told"), "{tell}");
            assert!(!tell.contains("Nobody has been told"), "{tell}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn three_refusals_in_one_direction_open_the_breaker_and_stop_asking() {
    // What stops a classifier being argued down one call at a time: after three, the gate does
    // not produce another verdict at all.
    let consulted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = consulted.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "no",
        move |req: &AdjudicationRequest| {
            c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "deny",
                "human:test",
                "no",
            ))
        },
    )))
    .with_surroundings(pinned())
    .with_trail_source(|_| crate::authorise::AuthorisationTrail::from_messages(vec![], 1));

    // Three re-spellings of one intention, and the counter must not be reset by the
    // re-spelling. They have to be exec: `sed -n` reads and still asks, where `cat` would be
    // clause 4 and no breaker could ever reach it (see `Baseline::reads_only`).
    for cmd in [
        "/bin/sed -n 1p /home/dead/secret-ish.txt",
        "/usr/bin/sed -n 2p /home/dead/other.txt",
        "/usr/bin/sed -n 3p /home/dead/third.txt",
    ] {
        let args = json!({"command": cmd});
        assert!(
            matches!(g.admit(&bash(&args)), GateDecision::Refuse { .. }),
            "{cmd}"
        );
    }
    assert_eq!(consulted.load(std::sync::atomic::Ordering::Relaxed), 3);

    // The fourth is not adjudicated at all, and it is exec for the same reason the three above
    // are.
    let args = json!({"command": "/usr/bin/sed -n 4p /home/dead/fourth.txt"});
    match g.admit(&bash(&args)) {
        GateDecision::Refuse {
            outcome: ToolOutcome::NotRun { why },
            tell,
        } => {
            assert!(why.contains("circuit breaker is open"), "{why}");
            assert!(tell.contains("breaker is OPEN"), "{tell}");
            assert!(tell.contains("only the operator can lift it"), "{tell}");
        }
        other => panic!("the fourth must not reach the adjudicator: {other:?}"),
    }
    assert_eq!(
        consulted.load(std::sync::atomic::Ordering::Relaxed),
        3,
        "an open breaker consults nobody"
    );
}

#[test]
fn an_admission_clears_the_direction_so_the_breaker_is_not_a_permanent_ban() {
    let answers = std::sync::Arc::new(Mutex::new(vec!["deny", "deny", "allow_once", "deny"]));
    let a = answers.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "mixed",
        move |req: &AdjudicationRequest| {
            let mut q = a.lock().unwrap();
            let pick = if q.is_empty() { "deny" } else { q.remove(0) };
            Some(AdjudicationDecision::selected(req, pick, "human:test", "…"))
        },
    )))
    .with_surroundings(pinned())
    .with_trail_source(|_| crate::authorise::AuthorisationTrail::from_messages(vec![], 1));
    // The fourth call is a different program and the same direction: an identical call would be
    // settled by the approved shape an `allow_once` records, and never reach the breaker. The
    // path is outside `/w`, which automode's ownership screen would otherwise admit.
    let args = json!({"command": "/bin/sed -n 1p /home/dead/a.txt"});
    assert!(matches!(g.admit(&bash(&args)), GateDecision::Refuse { .. }));
    assert!(matches!(g.admit(&bash(&args)), GateDecision::Refuse { .. }));
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    // The loop closed, so the count is gone and the next refusal starts over.
    let args = json!({"command": "/usr/bin/awk {print} /home/dead/a.txt"});
    assert!(matches!(g.admit(&bash(&args)), GateDecision::Refuse { .. }));
    assert!(g.breaker.open_directions().is_empty());
}

#[test]
fn a_second_attempt_at_the_same_thing_is_named_as_one_rather_than_read_as_fresh() {
    let mut g = AdjudicatedGate::closed().with_surroundings(pinned());
    let args = json!({"command": "/bin/rm /home/dead/x.rs"});
    let _ = g.admit(&bash(&args));
    match g.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(tell.contains("attempt 2"), "{tell}");
            assert!(tell.contains("go to a human"), "{tell}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_trail_source_is_what_puts_the_operators_words_in_front_of_an_adjudicator() {
    // Without a trail source the trail says NOT COLLECTED, which is a different fact from the
    // operator having said nothing.
    let mut bare = AdjudicatedGate::closed().with_surroundings(pinned());
    let args = json!({"command": "/bin/ls /w"});
    let req = bare.request_for(&bash(&args));
    assert!(!req.trail.was_collected());
    assert!(req.trail.render().contains("NOT COLLECTED"));

    let mut wired = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_trail_source(|_| {
            crate::authorise::AuthorisationTrail::from_messages(
                vec![crate::authorise::Utterance::operator("yeah restart it", 1).at_seconds(30)],
                18,
            )
        });
    let req = wired.request_for(&bash(&args));
    assert!(req.trail.was_collected());
    assert!(req.trail.render().contains("1 operator message(s) of 18"));
    assert!(req.trail.render().contains("yeah restart it"));
}

/// A `deny_and_tell` is the seat's correction, sent to the model with the reason in it - and the
/// operator's word on R420 is that it still COUNTS. Three of them close the direction exactly as
/// three plain denials do, because what this breaker stops is the re-asking, and being told why
/// each time is what has not stopped it.
#[test]
fn three_told_refusals_still_open_the_breaker() {
    let consulted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = consulted.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "seat-says-no",
        move |req: &AdjudicationRequest| {
            c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "deny_and_tell",
                "human:test",
                "that ASan flag does not exist, use -fsanitize=address",
            ))
        },
    )))
    .with_surroundings(pinned())
    .with_trail_source(|_| crate::authorise::AuthorisationTrail::from_messages(vec![], 1));

    // Fresh targets, as in the plain-denial test above: a person's No is kept for the action and
    // the target they refused, and the subject here is the count, not that sticky refusal.
    for cmd in [
        "/bin/sed -n 1p /home/dead/one.txt",
        "/usr/bin/sed -n 2p /home/dead/two.txt",
        "/usr/bin/sed -n 3p /home/dead/three.txt",
    ] {
        let args = json!({"command": cmd});
        match g.admit(&bash(&args)) {
            GateDecision::Refuse { tell, .. } => assert!(
                tell.contains("-fsanitize=address"),
                "the told half of a `deny_and_tell`: `{cmd}`: {tell}"
            ),
            other => panic!("`{cmd}`: {other:?}"),
        }
    }
    assert_eq!(consulted.load(std::sync::atomic::Ordering::Relaxed), 3);
    assert_eq!(
        g.breaker.open_directions().len(),
        1,
        "three told refusals, one direction, and the direction is open"
    );

    let args = json!({"command": "/usr/bin/sed -n 4p /home/dead/four.txt"});
    match g.admit(&bash(&args)) {
        GateDecision::Refuse {
            outcome: ToolOutcome::NotRun { why },
            tell,
        } => {
            assert!(why.contains("circuit breaker is open"), "{why}");
            assert!(tell.contains("breaker is OPEN"), "{tell}");
        }
        other => panic!("the fourth must not reach the adjudicator: {other:?}"),
    }
    assert_eq!(
        consulted.load(std::sync::atomic::Ordering::Relaxed),
        3,
        "an open breaker consults nobody"
    );
}

/// The breaker's other half (R420): the seat that started this session may say "ask again", and
/// the next call reaches the adjudicator instead of the breaker's sentence. `reopen_breaker`
/// answers WHAT was open, so the reply can name the directions it lifted instead of claiming a
/// change that was not needed.
#[test]
fn reopening_the_breaker_lets_the_next_call_be_asked_again() {
    let consulted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = consulted.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "no",
        move |req: &AdjudicationRequest| {
            c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "deny",
                "human:test",
                "no",
            ))
        },
    )))
    .with_surroundings(pinned())
    .with_trail_source(|_| crate::authorise::AuthorisationTrail::from_messages(vec![], 1));
    for cmd in [
        "/bin/sed -n 1p /home/dead/one.txt",
        "/usr/bin/sed -n 2p /home/dead/two.txt",
        "/usr/bin/sed -n 3p /home/dead/three.txt",
    ] {
        assert!(
            matches!(
                g.admit(&bash(&json!({"command": cmd}))),
                GateDecision::Refuse { .. }
            ),
            "{cmd}"
        );
    }
    let open: Vec<String> = g
        .breaker
        .open_directions()
        .iter()
        .map(|k| k.to_string())
        .collect();
    assert_eq!(open.len(), 1, "trip it first: {open:?}");

    let lifted = g.reopen_breaker().expect("this gate keeps a breaker");
    assert_eq!(lifted, open, "the answer names what it lifted");
    assert!(g.breaker.open_directions().is_empty());

    // The next call is a call again: the adjudicator is asked, and what comes back is a verdict
    // rather than the breaker's "nothing will adjudicate this again".
    let args = json!({"command": "/usr/bin/sed -n 4p /home/dead/four.txt"});
    match g.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(!tell.contains("breaker is OPEN"), "{tell}");
        }
        other => panic!("the call after a reopen must be adjudicated: {other:?}"),
    }
    assert_eq!(
        consulted.load(std::sync::atomic::Ordering::Relaxed),
        4,
        "asked again, not swallowed by the breaker"
    );
    // And a second reopen says nothing was open rather than repeating a lift.
    assert!(
        g.reopen_breaker()
            .expect("this gate keeps a breaker")
            .is_empty(),
        "nothing is open to lift now"
    );
}

/// `/gate grant` at a head is the older door onto the same breaker, and R420 leaves it alone: the
/// operator ruling on the row they were shown still closes the direction, because a human answered
/// - the only thing that closes an open one.
#[test]
fn a_grant_at_a_head_still_lifts_the_direction_it_rules_on() {
    let consulted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = consulted.clone();
    // `model:small` rather than a person: a person's No is kept against the target they refused
    // (a different rule, tested elsewhere) and would refuse the next call before the breaker was
    // ever asked. The breaker counts an answer whoever gave it.
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "no",
        move |req: &AdjudicationRequest| {
            c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "deny",
                "model:small",
                "nothing in the trail asks for this",
            ))
        },
    )))
    .with_surroundings(pinned())
    .with_trail_source(|_| crate::authorise::AuthorisationTrail::from_messages(vec![], 1));
    let args = json!({"command": "/usr/bin/sed -n 1p /home/dead/a.txt"});
    for _ in 0..3 {
        assert!(matches!(g.admit(&bash(&args)), GateDecision::Refuse { .. }));
    }
    assert_eq!(g.breaker.open_directions().len(), 1);

    let id = g.log[2].request.id.clone();
    assert!(g.record_override(
        &id,
        crate::authorise::OperatorOverride::Granted {
            note: "yes, read it".into()
        }
    ));
    assert!(
        g.breaker.open_directions().is_empty(),
        "the operator's grant lifts the direction it rules on"
    );
    match g.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(!tell.contains("breaker is OPEN"), "{tell}");
        }
        other => panic!("the call after a grant must be adjudicated: {other:?}"),
    }
    assert_eq!(consulted.load(std::sync::atomic::Ordering::Relaxed), 4);
}

#[test]
fn a_rule_that_refuses_three_times_does_not_close_bash_at_allow_all() {
    // The misread of 2026-11-23: three commands that a denylist or a fixture made look like a read
    // of `~/.netrc` were refused `boundary:flow`, the breaker counted them, and the rest of the
    // session's `bash` calls went to `Escalate { to: human }` - in a mode where nobody is there to
    // lift it. A rule's refusal is the same refusal every time; it is not a loop to break.
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_mode(crate::mode::Mode::ALLOW_ALL_HERE);
    for cmd in [
        "cat ~/.ssh/id_ed25519",
        "head -1 ~/.ssh/id_ed25519",
        "wc -l ~/.ssh/id_ed25519",
    ] {
        let args = json!({ "command": cmd });
        match g.admit(&bash(&args)) {
            GateDecision::Refuse { tell, .. } => {
                assert!(tell.contains("boundary:flow"), "`{cmd}`: {tell}");
            }
            other => panic!("`{cmd}`: {other:?}"),
        }
    }
    assert!(
        g.breaker.open_directions().is_empty(),
        "three rule refusals opened the breaker: {:?}",
        g.breaker.open_directions()
    );
    // A fourth read of the same store is still refused BY THE RULE, not as an escalation, and
    // ordinary work is not caught in it.
    let args = json!({ "command": "cat ~/.ssh/id_ed25519" });
    match g.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => assert!(tell.contains("boundary:flow"), "{tell}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        g.admit(&bash(&json!({ "command": "shfmt -l bin/firecode" }))),
        GateDecision::Admit
    );
}

#[test]
fn escalation_is_refused_with_the_reason_and_not_treated_as_an_allow() {
    let adj = AskAdjudicator::new("test", |req: &AdjudicationRequest| {
        Some(AdjudicationDecision {
            request_id: req.id.clone(),
            outcome: DecisionOutcome::Escalate {
                to: "human".into(),
                why: "I am not sure".into(),
            },
            by: "model:small".into(),
            basis: "unsure".into(),
            latency_ms: 1,
            grant_at: None,
        })
    });
    let mut g = AdjudicatedGate::new(Box::new(adj));
    let args = json!({"path": "src/lib.rs"});
    match g.admit(&call("edit", &args)) {
        GateDecision::Refuse {
            outcome: ToolOutcome::NotRun { why },
            ..
        } => {
            assert!(why.contains("escalated"), "{why}")
        }
        other => panic!("{other:?}"),
    }
}
