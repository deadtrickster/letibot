//! The card never shows a button whose effect the gate would decline, and a rung that disappears
//! says why and names the program doing the work.

use super::*;

/// `Grant::covers` refuses an unresolved action before it looks at coverage, so a session grant
/// over such a call could never cover anything: the operator would take it, be asked again, and
/// the audit row would show a standing permission that never fires.
///
/// The fixture is a redirect's target, which stays unresolved however read-only the program is: the
/// value decides WHICH file the bytes go to, and no stage of the reading shows that.
#[test]
fn an_unreadable_command_is_never_offered_a_session_grant() {
    let mut g = AdjudicatedGate::closed().with_surroundings(pinned());
    let args = json!({"command": "cat a.txt > $(mktemp)"});
    let req = g.request_for(&bash_at(&args, "s#1"));
    assert!(
        !req.resolved,
        "the premise: `$(mktemp)` decides a path that is not in the command text"
    );
    assert!(
        !req.options.iter().any(|o| o.id == "allow_session"),
        "the ladder offered a grant that could never cover anything: {:?}",
        req.options
    );
    // `allow_once` stays: this rung is about the standing grant, not about the call.
    assert!(req.options.iter().any(|o| o.id == "allow_once"));

    // The note says which rung is missing, why, and the word a person would have to rewrite.
    let note = req
        .options_note
        .as_deref()
        .expect("a rung was left off with nothing said about it");
    assert!(
        note.starts_with("not offered for the session: "),
        "the note has to say which rung it is about: {note}"
    );
    assert!(
        note.contains("meaning is not resolved"),
        "the note has to say why: {note}"
    );
    assert!(
        note.contains("mktemp"),
        "the note has to name the word: {note}"
    );
    assert_eq!(note.lines().count(), 1, "the card has one line: {note}");
}

/// The other side of the same rule, since 2026-11-26: a plain `$VAR` handed to a program that only
/// reads resolves to that program's class, so the card offers the standing rung. This is the ask
/// the operator answered by hand, once per session, for every read-only diagnostic they ran.
#[test]
fn a_plain_variable_in_a_readers_argument_is_offered_the_session_grant() {
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let args = json!({"command": "cat $X"});
    let req = g.request_for(&bash_at(&args, "s#1"));
    assert!(req.resolved, "a read of a path the shell names is a read");
    assert!(
        req.options.iter().any(|o| o.id == "allow_session"),
        "a grant taken here WOULD be honoured, so the rung belongs on the ladder: {:?}",
        req.options
    );
    assert_eq!(req.options_note, None, "a complete ladder explains nothing");
}

/// `admit` looks the selected option up in the ladder it built, so an id that is not there is a
/// refusal rather than an admission: an older head or a replayed answer leaves no dead grant on
/// the books.
#[test]
fn an_allow_session_over_an_unreadable_command_is_not_honoured() {
    struct Session;
    impl Adjudicator for Session {
        fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
            AdjudicationDecision::selected(req, "allow_session", "human:test", "yes")
        }
        fn describe(&self) -> String {
            "test".into()
        }
    }
    let mut g = AdjudicatedGate::new(Box::new(Session)).with_surroundings(pinned());
    let args = json!({"command": "cat a.txt > $(mktemp)"});
    let d = g.admit(&bash_at(&args, "s#1"));
    assert!(
        !matches!(d, GateDecision::Admit),
        "an option the request did not offer was honoured: {d:?}"
    );
    assert!(
        g.grants().is_empty(),
        "a grant that could never cover anything was recorded: {:?}",
        g.grants()
    );
}

/// The card and the recording site ask one function whether a grant taken here could cover a later
/// call, so a rung on the ladder is always a grant that can be kept: the two cannot disagree about
/// an answer the operator is about to give.
#[test]
fn a_session_rung_is_offered_only_where_a_grant_could_be_kept() {
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    for (command, offered) in [
        ("cat a.txt > $(mktemp)", false),
        ("awk '{print}' /w/a.rs", true),
    ] {
        let req = g.request_for(&bash_at(&json!({"command": command}), "s#1"));
        let has = req.options.iter().any(|o| o.id == "allow_session");
        assert_eq!(has, offered, "{command}");
        let baseline = req.reading.as_ref().expect("layer A read it");
        let kept = AdjudicatedGate::session_grant(
            baseline,
            req.class,
            &grant_program(baseline),
            String::new(),
            None,
        )
        .is_ok();
        assert_eq!(
            kept, has,
            "the card and the recording site disagree about `{command}`"
        );
    }
}

/// The other side of the same condition, so dropping the rung everywhere fails here rather than
/// passing quietly: at a point that grants for the session the rung is on the ladder, and a
/// complete ladder has nothing to explain.
#[test]
fn a_readable_command_is_offered_the_session_grant_and_the_card_is_silent() {
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    // Exec, so that the ladder is the exec one and not a read admitted by the mode.
    let args = json!({"command": "awk '{print}' /w/a.rs"});
    let req = g.request_for(&bash_at(&args, "s#1"));
    assert!(req.resolved);
    assert!(matches!(req.tier, Tier::MayApprove), "{:?}", req.tier);
    assert!(
        req.options.iter().any(|o| o.id == "allow_session"),
        "a grant taken here WOULD be honoured, so the rung belongs on the ladder: {:?}",
        req.options
    );
    assert_eq!(
        req.options_note, None,
        "a complete ladder has nothing to explain"
    );
}

/// A grant keyed on the last stage would be keyed on a word carrying no authority (`export`), so
/// the rung names the stage that does the work.
#[test]
fn the_session_rung_names_the_program_that_does_the_work() {
    // A measured boundary, because `cargo test` is a runner and a host with no boundary offers
    // neither standing rung.
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_boundary(Some(measured_boundary()), None)
        .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let measured = json!({
        "command": "cd /w && export CARGO_TARGET_DIR=$PWD/target && cargo test --offline -p x"
    });
    let req = g.request_for(&bash_at(&measured, "s#1"));
    let session = req
        .options
        .iter()
        .find(|o| o.id == "allow_session")
        .expect("the rung a readable command is offered");
    assert!(
        session.label.contains("cargo"),
        "the rung does not name the build: {:?}",
        session.label
    );
    assert!(
        !session.label.contains("export"),
        "the rung names the one stage with no authority: {:?}",
        session.label
    );

    // The label and the key are one choice, so a later `cargo ...` of the same shape is covered
    // and a later `export ...` is not. `cargo fmt` and not `cargo test`, because a grant over a
    // runner is never honoured on a host with no boundary.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let a = asked.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        move |req: &AdjudicationRequest| {
            a.fetch_add(1, Ordering::Relaxed);
            let opt = if req.target.contains("cargo fmt") {
                "allow_session"
            } else {
                "deny"
            };
            Some(AdjudicationDecision::selected(
                req,
                opt,
                "human:test",
                "yes",
            ))
        },
    )))
    .with_surroundings(pinned())
    .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let fmt = json!({"command": "cd /w && export CARGO_TARGET_DIR=$PWD/target && cargo fmt --all"});
    let _ = g.admit(&bash_at(&fmt, "s#1"));
    let taken = g.grants().first().expect("a grant was taken").clone();
    assert_eq!(taken.coverage[0].program, "cargo");

    // The same command again runs unasked, so the fixture is not consulted.
    let again =
        json!({"command": "cd /w && export CARGO_TARGET_DIR=$PWD/target && cargo fmt --check"});
    assert!(matches!(
        g.admit(&bash_at(&again, "s#2")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the grant did not settle the same command twice"
    );
    assert!(
        !matches!(
            g.admit(&bash_at(
                &json!({"command": "export LD_PRELOAD=/tmp/x.so"}),
                "s#3"
            )),
            GateDecision::Admit
        ),
        "a grant over the build admitted an environment change"
    );
}

/// Each operand is otherwise its own hole, so approving one file would not cover the same run
/// over two.
#[test]
fn a_shape_holds_across_a_different_number_of_operands() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let a = asked.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        move |req: &AdjudicationRequest| {
            a.fetch_add(1, Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "allow_session",
                "human:test",
                "yes",
            ))
        },
    )))
    .with_mode(crate::mode::Mode::WRITES_ALLOWED)
    .with_surroundings(pinned());

    let one = json!({"command": "sort -u /etc/hosts"});
    assert!(matches!(
        g.admit(&bash_at(&one, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);

    // One more file: the same run of operands, so the same shape.
    let more = json!({"command": "sort -u /etc/hosts /etc/hostname"});
    assert!(matches!(
        g.admit(&bash_at(&more, "s#2")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "a longer operand list asked the operator again"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:shape")
    );

    // The flag is still the flag: `sort -o` writes, so it is not that shape.
    let write = json!({"command": "sort -u -o /w/out /etc/hosts"});
    let _ = g.admit(&bash_at(&write, "s#3"));
    assert_ne!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:shape"),
        "a write was admitted by a read's shape"
    );
}

/// A rule over `export*` would admit every variable a later stage trusts, so the durable rung is
/// not offered; the session rung, which can settle this command, still is. The derivation is
/// `crate::permission`'s own test.
#[test]
fn no_durable_rule_is_offered_over_a_command_that_sets_state() {
    // A measured boundary for the reason above: without one both standing rungs go, and this
    // test is about which of them is offered.
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_boundary(Some(measured_boundary()), None)
        .with_mode(crate::mode::Mode::WRITES_ALLOWED)
        .with_permission(crate::permission::seed());
    let args =
        json!({"command": "export CARGO_TARGET_DIR=$PWD/target && cargo test --offline -p x"});
    let req = g.request_for(&bash_at(&args, "s#1"));
    assert!(
        !req.options.iter().any(|o| o.id == "allow_always"),
        "a rule was offered that the matcher would never honour, or that would \
         blanket-allow every variable: {:?}",
        req.options
    );
    assert!(
        req.options.iter().any(|o| o.id == "allow_session"),
        "the offer that CAN settle this command was dropped too: {:?}",
        req.options
    );
}

/// A label is a button and not a paragraph. The ladder at a once-only point used to explain its own
/// mode inside the Deny rung, and the two rungs that end every ladder are the same two words
/// everywhere: what a grant lasts is the card's sentence, drawn in the half that scrolls.
#[test]
fn every_rung_is_one_line_and_the_two_refusals_are_one_shape() {
    let offer = offered(Some("sed -i*"), "sed");
    let ladders = [
        always_ask_options(),
        options(&offer, crate::mode::GrantScope::Session),
        options(&offer, crate::mode::GrantScope::Once),
        view_grant_options(crate::view::ViewAccess::Read, None),
        view_grant_options(crate::view::ViewAccess::Write, None),
        view_grant_options(
            crate::view::ViewAccess::Read,
            Some(std::path::Path::new("/build/tmp/leakidx-wt")),
        ),
        view_grant_options(
            crate::view::ViewAccess::Write,
            Some(std::path::Path::new(
                "/build/tmp/a-folder-name-that-is-far-too-long-for-one-card-line",
            )),
        ),
        memory_grant_options(),
    ];
    for opts in &ladders {
        for o in opts {
            assert!(!o.label.contains('\n'), "a two-line label: {}", o.label);
            assert!(
                o.label.len() <= 90,
                "`{}` is a paragraph, not a button",
                o.label
            );
            // The mode's story belongs to the card, so no label names the mode or points at a
            // rung by an id a person never sees.
            assert!(!o.label.contains("mode `"), "{}", o.label);
            assert!(!o.label.contains("allow_session"), "{}", o.label);
            assert!(!o.label.contains("allow_always"), "{}", o.label);
        }
    }
    // The two refusals, spelled once: a head types the reason on either, so neither describes
    // itself differently from the other.
    for opts in [&ladders[1], &ladders[2]] {
        let deny = opts.iter().find(|o| o.id == "deny").expect("a refusal");
        let tell = opts
            .iter()
            .find(|o| o.id == "deny_and_tell")
            .expect("the second refusal");
        assert_eq!(deny.label, "Deny");
        assert_eq!(tell.label, "Deny, and tell the model why");
    }
    // The view grant's ladder ends in its own refusal, and it is one line too.
    let view = &ladders[3];
    assert_eq!(
        view.iter()
            .find(|o| o.id == "deny")
            .expect("a refusal")
            .label,
        "No — leave it outside the view"
    );
}

/// A grant that lasts for the session says so in its kind: `AllowOnce` there is a head reading the
/// rung as one call, which is the difference between a reason typed on it and words it refuses.
#[test]
fn a_session_grant_is_marked_as_one() {
    let view = view_grant_options(crate::view::ViewAccess::Read, None);
    for id in ["grant_ro", "grant_rw"] {
        let o = view.iter().find(|o| o.id == id).expect("the rung");
        assert!(
            o.label.contains("for the rest of the session"),
            "{}",
            o.label
        );
        assert_eq!(
            o.kind,
            OptionKind::AllowSession,
            "`{id}` says it lasts for the session and is marked otherwise"
        );
    }
    let memory = memory_grant_options();
    assert_eq!(
        memory
            .iter()
            .find(|o| o.id == "grant_memory_session")
            .expect("the session grant")
            .kind,
        OptionKind::AllowSession
    );
}

/// The operator's card, 2026-11-29: `ls …; which firecode; firecode --help | head` offered "Allow
/// `ls, which, firecode, head` (this class)", and the grant it wrote admitted the next
/// unclassifiable `firecode …`. The one-shot answers stay; only the class goes.
#[test]
fn the_operators_card_holding_an_unclassified_program_offers_no_session_rung() {
    for (command, culprit) in [
        (
            "ls -la /w; which firecode; firecode --help | head",
            "firecode",
        ),
        ("ls -la /w; frobnicate --x", "frobnicate"),
    ] {
        let mut g = AdjudicatedGate::closed()
            .with_surroundings(pinned())
            .with_boundary(Some(measured_boundary()), None)
            .with_mode(crate::mode::Mode::WRITES_ALLOWED);
        let args = json!({"command": command});
        let req = g.request_for(&bash_at(&args, "s#1"));
        let baseline = req.reading.as_ref().expect("layer A read it");
        assert!(
            baseline.intents.contains(&crate::intent::Intent::Unknown),
            "the premise: a program in it is unclassified — {command}"
        );
        assert!(
            !req.options.iter().any(|o| o.id == "allow_session"),
            "the ladder offered a grant over a reading it could not make: {command}: {:?}",
            req.options
        );
        assert!(
            req.options.iter().any(|o| o.id == "allow_once"),
            "the call itself is still decidable: {command}"
        );
        // Neither does a durable rule derive: several segments are missing, and
        // `permission::the_rule_that_admits` answers one command's words or nothing at all.
        assert!(
            !req.options.iter().any(|o| o.id == "allow_always"),
            "a rule was offered that no single command's words could settle: {command}: {:?}",
            req.options
        );
        let note = req
            .options_note
            .as_deref()
            .expect("a rung was left off with nothing said about it");
        assert!(
            note.starts_with("not offered for the session: "),
            "the note has to say which rung it is about: {note}"
        );
        assert!(note.contains("not classified"), "and why: {note}");
        assert!(note.contains(culprit), "and which word: {note}");
        assert_eq!(note.lines().count(), 1, "the card has one line: {note}");
    }
}

/// The other side, so withdrawing the rung everywhere would fail here rather than pass quietly: the
/// operator's own words were *a `ls; which x` card still does*.
#[test]
fn a_card_of_classified_programs_still_offers_the_session_rung() {
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_boundary(Some(measured_boundary()), None)
        .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    for command in [
        // The operator's `ls; which x`: a plain reading, admitted unasked at this mode and
        // offered the rung all the same.
        "ls -la /w; which cargo",
        // And the same shape as a card that is really drawn, because `sed` runs a language.
        "ls -la /w; which cargo; sed -n 1p /w/a.rs",
    ] {
        let req = g.request_for(&bash_at(&json!({"command": command}), "s#1"));
        assert!(
            req.options.iter().any(|o| o.id == "allow_session"),
            "a reading that names every program is grantable: {command}: {:?}",
            req.options
        );
        assert_eq!(req.options_note, None, "a complete ladder explains nothing");
    }
}

/// A runner is not a program a class describes: `env FOO=1 ls` is `env` to the key, and the next
/// call's `env` may run anything. The exact command is still offered, since a grant keyed on the
/// arguments is a grant for one call - which the card already has, as `allow_once` and the rule.
#[test]
fn a_runner_card_offers_the_exact_command_and_no_session_rung() {
    let mut g = AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_boundary(Some(measured_boundary()), None)
        .with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let args = json!({"command": "env FOO=1 ls -la /w"});
    let req = g.request_for(&bash_at(&args, "s#1"));
    let ids: Vec<&str> = req.options.iter().map(|o| o.id.as_str()).collect();
    assert!(
        !ids.contains(&"allow_session"),
        "a grant keyed on `env` covers whatever the next `env` runs: {ids:?}"
    );
    let always = req
        .options
        .iter()
        .find(|o| o.id == "allow_always")
        .expect("the exact subcommand is what a person means by `this one`");
    assert!(
        always.label.contains("env FOO=1 ls -la /w"),
        "the durable rung writes one command's words, not a class: {:?}",
        always.label
    );
    let note = req.options_note.clone().unwrap_or_default();
    assert!(
        note.contains("runs a program its arguments name") && note.contains("`env`"),
        "the card says why, and names the runner: {note}"
    );
}
