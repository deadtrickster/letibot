//! Approved shapes, seeded classes, standing grants, and who is adjudicating.

use super::*;

/// [`NO_PROGRAM`] is a key and not a noun: it must match nothing a command produces, so a grant
/// taken over `bash` cannot cover a `write`. Printed into a label it becomes a placeholder standing
/// where a person is asked to decide, so a path-shaped call says what the grant covers instead.
#[test]
fn the_session_option_names_a_program_or_says_it_is_a_class_and_never_a_placeholder() {
    // The sentinel is a key and must never reach a label.
    for (program, offered) in [
        (
            NO_PROGRAM,
            options(&offered(None, NO_PROGRAM), crate::mode::GrantScope::Session),
        ),
        (
            "cargo",
            options(&offered(None, "cargo"), crate::mode::GrantScope::Session),
        ),
        (
            "cargo",
            options(
                &offered(Some("cargo test"), "cargo"),
                crate::mode::GrantScope::Session,
            ),
        ),
    ] {
        for o in &offered {
            assert!(
                !o.label.contains(NO_PROGRAM),
                "the sentinel key {NO_PROGRAM:?} reached a label for {program:?}: {:?}",
                o.label
            );
            assert!(
                !(o.label.contains('<') && o.label.contains('>')),
                "a placeholder reached a label: {:?}",
                o.label
            );
        }
    }

    // The two cases still say different things: naming the program is the point when there is
    // one.
    let named = options(&offered(None, "cargo"), crate::mode::GrantScope::Session);
    let session = named
        .iter()
        .find(|o| o.id == "allow_session")
        .expect("the session rung");
    assert!(session.label.contains("cargo"), "{:?}", session.label);
    assert!(session.label.contains("this class"), "{:?}", session.label);

    let class_only = options(&offered(None, NO_PROGRAM), crate::mode::GrantScope::Session);
    let session = class_only
        .iter()
        .find(|o| o.id == "allow_session")
        .expect("the session rung");
    assert_eq!(
        session.label, "Allow this class for the rest of the session",
        "a call with no program must name the class, not a placeholder"
    );

    // The ladder is otherwise unchanged: same ids, same order, and the durable rung only where
    // the matcher would honour it.
    let with_durable = options(
        &offered(Some("cargo test"), "cargo"),
        crate::mode::GrantScope::Session,
    );
    let ids: Vec<&str> = with_durable.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "allow_once",
            "allow_session",
            "allow_always",
            "deny",
            "deny_and_tell"
        ],
        "the ladder's shape moved"
    );
    let without_durable = options(&offered(None, "cargo"), crate::mode::GrantScope::Session);
    let no_durable: Vec<&str> = without_durable.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        no_durable,
        vec!["allow_once", "allow_session", "deny", "deny_and_tell"],
        "a rung the matcher would ignore is left off rather than shown and declined"
    );
}

/// A host admitted once is not a first contact again, and a refused contact stays unseen: the
/// rule keys on what was admitted, not on what was asked.
#[test]
fn an_admitted_contact_makes_the_host_seen_and_a_refused_one_does_not() {
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        move |req: &AdjudicationRequest| {
            let opt = if req.target.contains("refused.example") {
                "deny"
            } else {
                "allow_once"
            };
            Some(AdjudicationDecision::selected(
                req,
                opt,
                "human:test",
                "ruled",
            ))
        },
    )))
    .with_surroundings(pinned());
    let unseen = |g: &AdjudicatedGate, cmd: &str| {
        matches!(
            g.baseline_for(&bash_at(&json!({"command": cmd}), "probe"))
                .tier,
            Tier::AlwaysAsk {
                rule: "network_egress_to_an_unseen_host",
                ..
            }
        )
    };

    assert!(
        unseen(&g, "curl -s https://api.example.org/v1/x"),
        "a first contact"
    );
    let one = json!({"command": "curl -s https://api.example.org/v1/x"});
    assert!(matches!(
        g.admit(&bash_at(&one, "s#1")),
        GateDecision::Admit
    ));
    assert!(
        !unseen(&g, "curl -s https://api.example.org/v1/y"),
        "the second contact with an admitted host is not a first one"
    );

    assert!(unseen(&g, "curl -s https://refused.example/x"));
    let bad = json!({"command": "curl -s https://refused.example/x"});
    assert!(!matches!(
        g.admit(&bash_at(&bad, "s#2")),
        GateDecision::Admit
    ));
    assert!(
        unseen(&g, "curl -s https://refused.example/y"),
        "a refused host is still unseen"
    );
}

/// The shape is the parse with its literals holed, so a second call is a different command asking
/// the same question. Only an answer "for the session" at a point whose grants are per session
/// records one.
#[test]
fn a_shape_the_operator_approved_is_not_asked_twice() {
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

    // Outside the workspace, so the read asks rather than being settled by clause 4.
    let one = json!({"command": "sort -u /etc/hosts"});
    assert!(matches!(
        g.admit(&bash_at(&one, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);

    // A different file: one shape.
    let two = json!({"command": "sort -u /etc/hostname"});
    assert!(matches!(
        g.admit(&bash_at(&two, "s#2")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same shape asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:shape")
    );

    // A flag is where a command changes kind, so this is not that shape.
    let write = json!({"command": "sort -u -o /w/out /etc/hosts"});
    let _ = g.admit(&bash_at(&write, "s#3"));
    assert_ne!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:shape"),
        "a write was admitted by a read's shape"
    );

    // A deletion is never settled by a shape: operands are holed, and destruction is judged by
    // scope, so an approval over one directory must not stand in for another.
    let del = json!({"command": "rm -rf /w/target"});
    let _ = g.admit(&bash_at(&del, "s#4"));
    let del2 = json!({"command": "rm -rf /w/build"});
    let _ = g.admit(&bash_at(&del2, "s#5"));
    assert_ne!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:shape"),
        "a second deletion of the same shape was admitted by its shape"
    );
}

/// The cache is persisted because a restart is exactly when an in-memory one would throw away
/// every approval the operator had given.
#[test]
fn a_shape_approved_in_an_earlier_session_is_not_asked_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let a = asked.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        move |req: &AdjudicationRequest| {
            a.fetch_add(1, Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "allow_once",
                "human:test",
                "yes",
            ))
        },
    )))
    .with_mode(crate::mode::Mode::WRITES_ALLOWED)
    .with_surroundings(pinned());

    // What the previous session wrote down: the shape and the class, spelled the way the row
    // holds it. Outside the workspace, because a read inside it is clause 4's.
    let first = json!({"command": "sort -u /etc/hosts"});
    let class = {
        let mut probe = AdjudicatedGate::closed().with_surroundings(pinned());
        let _ = probe.admit(&bash_at(&first, "s#0"));
        probe.log.last().expect("a row").request.class.to_string()
    };
    let shape = crate::adjudicate::shape_of(&crate::intent::Baseline::of_command(
        "sort -u /etc/hosts",
        &pinned(),
    ))
    .expect("a command has a shape");

    assert_eq!(g.seed_shapes([(shape, class)]), 1);

    // A different line and file: one shape, and nobody is asked.
    let now = json!({"command": "sort -u /etc/hostname"});
    assert!(matches!(
        g.admit(&bash_at(&now, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        0,
        "a shape approved before the restart was asked about again"
    );
}

/// A standing grant is checked against the intents layer A read, so the flag that turns a read
/// into a write is another call: `sort` for the session is not `sort -o`.
#[test]
fn a_session_grant_over_a_read_does_not_cover_its_write_flag() {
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

    // Outside the workspace, so the read asks rather than being settled by clause 4.
    let read = json!({"command": "sort -u /etc/hosts"});
    assert!(matches!(
        g.admit(&bash_at(&read, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);

    // The same read of another file: the grant was taken for this.
    let again = json!({"command": "sort -u /etc/hostname"});
    assert!(matches!(
        g.admit(&bash_at(&again, "s#2")),
        GateDecision::Admit
    ));
    // `allow_session` seeds a shape as well as a grant, and a shape is checked first, so the
    // same read returns as the approved shape. Either way it is not asked again.
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:shape")
    );
    assert_eq!(asked.load(Ordering::Relaxed), 1, "a read of `sort` asked");

    // `-o` writes the sorted text to a file, which is not what the grant was taken for.
    let write = json!({"command": "sort -u -o /w/out /etc/hosts"});
    let _ = g.admit(&bash_at(&write, "s#3"));
    assert_ne!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant"),
        "a standing grant over `sort`'s read admitted `sort -o`"
    );
    assert_eq!(
        asked.load(Ordering::Relaxed),
        2,
        "the write was not put to the operator"
    );
}

/// The unconfined host, which is where this would otherwise have gone no further. A script INSIDE
/// the checkout on a host with no boundary used to be refused outright - "a grant cannot stand in
/// for the file that will exist by the next run" - and that sentence is what the digest answers, so
/// the session rung comes back for a pinned script. The DURABLE rule does not come back: it
/// outlives the session and nothing re-reads the bytes when it fires.
#[test]
fn a_pinned_script_comes_back_on_an_unconfined_host_and_a_durable_rule_does_not() {
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        |req: &AdjudicationRequest| {
            Some(AdjudicationDecision::selected(
                req,
                "allow_session",
                "human:test",
                "yes",
            ))
        },
    )))
    .with_mode(crate::mode::Mode::WRITES_ALLOWED)
    .with_boundary(None, None)
    .with_surroundings(pinned());
    let ids =
        |req: &AdjudicationRequest| req.options.iter().map(|o| o.id.clone()).collect::<Vec<_>>();

    // A script in the checkout, on a host with no boundary. Spelled relative, which is what makes
    // it `runs_project_code` and therefore the call this refusal was written for.
    let run = json!({"command": "bash scripts/check.sh"});
    let script = one_script("scripts/check.sh", "cargo test\n");
    let pinned_call = bash_script_at(&run, "s#1", std::slice::from_ref(&script));
    let offered = ids(&g.request_for(&pinned_call));
    assert!(
        offered.contains(&"allow_session".to_string()),
        "a pinned script was still refused on an unconfined host: {offered:?}"
    );
    assert!(
        !offered.contains(&"allow_always".to_string()),
        "a durable rule came back for an unconfined script run: {offered:?}"
    );

    // And the shape R416 was filed for has no pin at all - `-m` is not a script file - so it keeps
    // the refusal it has always had, with the sentence that says why.
    let venv = json!({
        "command": "/build/tmp/venv/bin/python -m pytest /build/tmp/venv/tests/test_cache.py"
    });
    let bare = g.request_for(&bash_at(&venv, "s#2"));
    let unoffered = ids(&bare);
    assert!(
        !unoffered.contains(&"allow_session".to_string()),
        "an unpinned script run got a session rung on an unconfined host: {unoffered:?}"
    );
    assert!(
        bare.options_note
            .as_deref()
            .is_some_and(|n| n.contains("cannot stand in for the file")),
        "the refusal lost its reason: {:?}",
        bare.options_note
    );
}

/// R436 item 2, end to end. `bash deploy.sh` is not a shape the gate may settle from cache (a
/// script carries `ExecuteCode`, and `shape_may_stand_in` refuses that), so the session grant is
/// the only thing that can admit the second call - and the grant is pinned to the file's bytes.
/// The three cases are the operator's: the same script runs again unasked, an edited one asks, and
/// another path asks.
#[test]
fn a_session_grant_over_a_script_is_pinned_to_its_bytes() {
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

    let run = json!({"command": "bash /w/deploy.sh"});
    let at_these_bytes = one_script("/w/deploy.sh", "echo one\n");
    assert!(matches!(
        g.admit(&bash_script_at(
            &run,
            "s#1",
            std::slice::from_ref(&at_these_bytes)
        )),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);

    // The same script, untouched. This is the ask the item exists to stop.
    assert!(matches!(
        g.admit(&bash_script_at(
            &run,
            "s#2",
            std::slice::from_ref(&at_these_bytes)
        )),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "an untouched script asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );

    // The file rewritten under the grant. Same path, same program, different code - which is the
    // whole reason the pin carries a digest and not only a path.
    let edited = one_script("/w/deploy.sh", "echo two; rm -rf /w/build\n");
    let _ = g.admit(&bash_script_at(&run, "s#3", std::slice::from_ref(&edited)));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        2,
        "a rewritten script ran on the strength of an answer about the old bytes"
    );
    assert!(
        !matches!(
            g.log.last().map(|r| r.decision.by.as_str()),
            Some("gate:session-grant")
        ),
        "a rewritten script was admitted by the pin on the old bytes"
    );

    // A different path is a different script: the answer was about `deploy.sh`.
    let other = one_script("/w/other.sh", "echo one\n");
    let _ = g.admit(&bash_script_at(&run, "s#4", std::slice::from_ref(&other)));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        3,
        "another script ran on `deploy.sh`'s grant"
    );
}

/// R436's tail, end to end. The first half unwrapped the single named stage, but the offer and the
/// lookup of the session rung both keyed the grant on [`crate::intent::Baseline::programs`], which
/// still held the wrapper word - so `timeout 900 cargo test -p x` was refused for the session rung
/// (`runs_its_arguments` rejects `timeout`) and a session asked about the same bounded build every
/// time. The offer, the grant and the next call all go through the unwrapped keys now.
#[test]
fn a_session_grant_is_offered_over_a_bounded_call_and_covers_its_next_run() {
    // The ticket's own line: a bounded build is offered the session rung, and the rung names the
    // build rather than the deadline. A measured boundary, because `cargo test` is a runner and a
    // host with no boundary offers neither standing rung.
    let mut g = AdjudicatedGate::closed()
        .with_mode(crate::mode::Mode::WRITES_ALLOWED)
        .with_boundary(Some(measured_boundary()), None)
        .with_surroundings(pinned());
    let req = g.request_for(&bash_at(
        &json!({"command": "timeout 900 cargo test -p x"}),
        "s#1",
    ));
    let session = req
        .options
        .iter()
        .find(|o| o.id == "allow_session")
        .expect("a bounded call was still refused the session rung");
    assert!(
        session.label.contains("cargo"),
        "the rung does not name the build: {:?}",
        session.label
    );

    // And the flow the ticket describes: asked about a bounded call, the operator says yes, and the
    // next identical call comes back unasked. No boundary here, and `cargo fmt` rather than `cargo
    // test`, because on a host with no boundary a runner offers no standing rung at all - the ask
    // this test is about is the one a wrapper used to cause on every call of a build.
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

    let call = json!({"command": "timeout 900 cargo fmt --all"});

    // The operator says yes to the bounded call, and the grant is taken on the build.
    assert!(matches!(
        g.admit(&bash_at(&call, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    assert_eq!(
        g.grants()
            .first()
            .map(|grant| grant.coverage[0].program.clone()),
        Some("cargo".to_string()),
        "the grant was keyed on the wrapper, not on the build"
    );

    // The same bounded build runs unasked, on the strength of that grant.
    assert!(matches!(
        g.admit(&bash_at(&call, "s#2")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same bounded build asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// R438's third report (cc@dead #4143), end to end. A child ran its build under a priority AND a cpu
/// mask - `nice -n 19 taskset -c 24-31 cargo …` - and was asked about it every time: `taskset` was in
/// no table, so the whole line read as unclassified, and a key that unwrapped only one layer would
/// still have named the wrapper. The rung names the build, the grant is taken on the build, and the
/// next run of the same line comes back unasked.
#[test]
fn a_session_grant_covers_a_build_wrapped_in_a_priority_and_a_cpu_mask() {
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

    let call = json!({"command": "nice -n 19 taskset -c 24-31 cargo fmt --all"});

    // The rung the card offers names the build, not the two wrappers in front of it.
    let req = g.request_for(&bash_at(&call, "s#1"));
    let session = req
        .options
        .iter()
        .find(|o| o.id == "allow_session")
        .expect("a build wrapped twice was refused the session rung");
    assert!(
        session.label.contains("cargo"),
        "the rung does not name the build: {:?}",
        session.label
    );

    assert!(matches!(
        g.admit(&bash_at(&call, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    assert_eq!(
        g.grants()
            .first()
            .map(|grant| grant.coverage[0].program.clone()),
        Some("cargo".to_string()),
        "the grant was keyed on a wrapper, not on the build"
    );

    // The same wrapped build runs unasked on the strength of that grant. This is the complaint: a
    // child that ran this line two hundred times a day was asked about it two hundred times.
    assert!(matches!(
        g.admit(&bash_at(&call, "s#2")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same wrapped build asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// R436 tail, the operator's live shape: `cd` + env assignments + `timeout` + `sh <in-project
/// script>` piped to `tail`, refused for the session rung with a note naming `timeout` AND
/// `exec`. Two causes, one fix path: `timeout` was the wrapper word in the key (the keys fix),
/// and `exec` is the SCRIPT's own last line - `exec cargo clippy "$@"` - folded in with the body,
/// so it is a program the call runs like any other and not anything to do with the `-- -D
/// warnings` arguments, which are cargo's. The pin, now made for a compound line whose other
/// stages only move or read, is what lets the whole line be granted.
#[test]
fn a_bounded_script_run_with_a_piped_tail_is_offered_and_covered() {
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

    // The gate's own clippy gate, at the bytes that matter: the `exec` line is where `exec`
    // comes from.
    let script = one_script(
        "scripts/clippy-gate.sh",
        "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
    );
    let call = json!({"command": "cd /w && CARGO_TARGET_DIR=/w/target RUSTC_WRAPPER=/w/bin/sccache TMPDIR=/tmp timeout 900 sh scripts/clippy-gate.sh -p letibot-tools --all-targets -- -D warnings 2>&1 | tail -30"});
    let pinned_call = bash_script_at(&call, "s#1", std::slice::from_ref(&script));

    // The rung is on the ladder - on a host with no boundary, which is the harder half: the line
    // runs code the agent wrote, and only the pin brings the session rung back.
    let req = g.request_for(&pinned_call);
    assert!(
        req.options.iter().any(|o| o.id == "allow_session"),
        "the live shape was still refused the session rung: {:?}",
        req.options_note
    );

    // The operator says yes, and the grant carries the whole line - including `exec`, the body's
    // own last word, and NOT the `timeout` wrapper word.
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#1", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let taken = g.grants().first().expect("a grant was taken").clone();
    assert!(
        taken.coverage[0].program.contains("exec"),
        "the body's `exec` did not ride the grant: {}",
        taken.coverage[0].program
    );
    assert!(
        !taken.coverage[0].program.contains("timeout"),
        "the grant was keyed on the wrapper: {}",
        taken.coverage[0].program
    );

    // The same line again runs unasked, on the strength of that grant and its pin.
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#2", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same bounded script run asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// R455's live shape (the R453 session, `sh …/gates.sh`, asked again on every rerun): the wrapper
/// chain is not on the line, it is in a shell FUNCTION inside the script —
/// `n() { nice -n 19 taskset -c 24-31 "$@"; }` and then `n cargo test …`. The call's program word is
/// `n`, which no table has ever heard of, so the reading carried `Intent::Unknown` and the gate said
/// "a program in it is not classified" and withdrew the session rung. The SAME build spelled inline
/// (`nice -n 19 taskset -c 24-31 cargo test …`) has always been offered it: the body is nothing but
/// reach-neutral wrappers handing the line to `"$@"`, so the call runs exactly that command, and the
/// pin over the script's bytes is what makes the whole line grantable.
#[test]
fn a_wrapper_function_in_a_script_is_offered_and_covered_by_its_chain() {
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

    let script = one_script(
        "scripts/gates.sh",
        "#!/bin/sh\nset -eu\nn() { nice -n 19 taskset -c 24-31 \"$@\"; }\nn cargo test -p letibot-tools --lib todo 2>&1 | grep -E \"test result|^error\" | head -20\n",
    );
    let call = json!({"command": "sh scripts/gates.sh"});

    // The reading first: no program in it is unclassified any more, so the rung is on the ladder.
    let req = g.request_for(&bash_script_at(&call, "s#1", std::slice::from_ref(&script)));
    let baseline = req.reading.as_ref().expect("layer A read the script");
    assert!(
        !baseline.intents.contains(&crate::intent::Intent::Unknown),
        "the wrapper function was still read as a program nobody classifies: {:?}",
        baseline.intents
    );
    assert!(
        req.options.iter().any(|o| o.id == "allow_session"),
        "the live shape was still refused the session rung: {:?}",
        req.options_note
    );

    // The operator says yes, and the grant is keyed on the program the chain runs.
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#1", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let taken = g.grants().first().expect("a grant was taken").clone();
    assert!(
        taken.coverage[0].program.contains("cargo"),
        "the grant was not keyed on what the chain runs: {}",
        taken.coverage[0].program
    );

    // The same script again runs unasked, on the strength of that grant and its pin.
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#2", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same wrapper-function gate script asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// The same rule's refusal side at the rung, which is the half that keeps it honest: a function whose
/// body runs anything besides the wrappers must not become grantable by hiding behind a name. A body
/// that runs `rm -rf`, that `eval`s the call's words, that writes to a file of its own, or that moves
/// the `PATH` the program is found on, leaves the call unclassified — and the rung is still withdrawn,
/// with the reason said. (`rm -rf` gets the always-ask sentence rather than the unclassified one:
/// that list outranks it, and no standing permission reaches either.)
#[test]
fn a_function_running_more_than_wrappers_is_still_refused_the_session_rung() {
    for (body, why, note_says) in [
        ("rm -rf \"$@\"", "a program of its own", "always-ask"),
        ("eval \"$@\"", "the call's words as code", "not classified"),
        (
            "nice -n 19 \"$@\" > /tmp/build.log",
            "a redirect the call never named",
            "not classified",
        ),
        (
            "env PATH=/tmp:$PATH nice \"$@\"",
            "a moved PATH chooses which program runs",
            "not classified",
        ),
    ] {
        let mut g = AdjudicatedGate::closed()
            .with_surroundings(pinned())
            .with_mode(crate::mode::Mode::WRITES_ALLOWED);
        let script = one_script(
            "scripts/gates.sh",
            &format!("#!/bin/sh\nset -eu\nn() {{ {body}; }}\nn target/debug\n"),
        );
        let call = json!({"command": "sh scripts/gates.sh"});
        let req = g.request_for(&bash_script_at(&call, "s#1", std::slice::from_ref(&script)));
        let baseline = req.reading.as_ref().expect("layer A read the script");
        assert!(
            baseline.intents.contains(&crate::intent::Intent::Unknown),
            "the premise, `{body}` ({why}): no unclassified program was left to refuse: {:?}",
            baseline.intents
        );
        assert!(
            !req.options.iter().any(|o| o.id == "allow_session"),
            "the ladder offered a grant over a reading it could not make: {body}: {:?}",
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
        assert!(
            note.contains(note_says),
            "and the reason for `{body}` ({why}): {note}"
        );
    }
}

/// R438's fourth report (cc@letibot-d5d): `nproc; ENV=… sh scripts/clippy-gate.sh … | tail -4` lost
/// the script pin and came back "runs a program its arguments name - `sh`, `exec`", while the same
/// script run without the leading `nproc` was offered `allow_session`. A stage that prints a kernel
/// counter is not a second act: the pin is about the script's bytes, and `nproc` adds no reach, no
/// path and no code. The bystander test is the same one that already lets `cd` place the run and
/// `tail` rewrite the stream.
#[test]
fn a_script_pin_survives_a_box_fact_beside_the_run() {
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

    let script = one_script(
        "scripts/clippy-gate.sh",
        "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
    );
    for call in [
        // The reported line, and the same shape with the `cd`, the env assignments and the deadline
        // back on it: the bystanders are several, of three different families, at once.
        json!({"command": "nproc; sh scripts/clippy-gate.sh -p letibot-tools --all-targets -- -D warnings 2>&1 | tail -4"}),
        json!({"command": "nproc; cd /w && CARGO_TARGET_DIR=/w/target timeout 900 sh scripts/clippy-gate.sh -p letibot-tools --all-targets -- -D warnings 2>&1 | tail -30"}),
    ] {
        let pinned_call = bash_script_at(&call, "s#1", std::slice::from_ref(&script));
        let req = g.request_for(&pinned_call);
        assert!(
            req.options.iter().any(|o| o.id == "allow_session"),
            "{} was still refused the session rung: {:?}",
            call["command"].as_str().unwrap_or("?"),
            req.options_note
        );
    }

    // And the flow the report is about: asked once, the operator says yes, and the same line the
    // child runs on every commit comes back unasked.
    let call = json!({"command": "nproc; sh scripts/clippy-gate.sh -p letibot-tools --all-targets -- -D warnings 2>&1 | tail -4"});
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#1", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let taken = g.grants().first().expect("a grant was taken").clone();
    assert!(
        taken.coverage[0].program.contains("exec"),
        "the body's `exec` did not ride the grant: {}",
        taken.coverage[0].program
    );
    // What the grant is actually keyed on: not the runner's name alone, and not the bystander at
    // all, but this file at these bytes. That is the whole of what the operator agreed to.
    let pin = taken.coverage[0]
        .script
        .clone()
        .expect("the grant carries the script pin, not a permission over `sh`");
    assert!(
        pin.path.ends_with("scripts/clippy-gate.sh"),
        "pinned to the wrong file: {}",
        pin.path
    );
    assert_eq!(
        pin.digest.len(),
        64,
        "the pin is not a sha256: {}",
        pin.digest
    );
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#2", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same script run behind `nproc` asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// Two names the report listed that this row did NOT take, for the reason `intent::BOX_FACTS` already
/// gives in its own doc: `date -s` sets the clock and `hostname NAME` sets the host's name.
/// [`crate::grant::READ_ONLY_HELPER`] is not only the pin's test of a bystander - `Grant::covers`
/// filters these names out of what a grant has to name - so a `date` in that list would let
/// `cargo build && date -s 2030-01-01` ride a grant taken over the build. A line with one of them in
/// it keeps asking, and this is the test that says it is on purpose.
#[test]
fn a_bystander_with_a_mutating_spelling_keeps_the_script_asking() {
    let mut g = AdjudicatedGate::closed()
        .with_mode(crate::mode::Mode::WRITES_ALLOWED)
        .with_surroundings(pinned());
    let script = one_script(
        "scripts/clippy-gate.sh",
        "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
    );
    for command in [
        "date; sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4",
        "hostname; sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4",
        // And a bystander that really does work is no bystander at all.
        "rm -rf /w/build; sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4",
    ] {
        let call = json!({"command": command});
        let req = g.request_for(&bash_script_at(&call, "s#1", std::slice::from_ref(&script)));
        assert!(
            !req.options.iter().any(|o| o.id == "allow_session"),
            "{command} was offered the session rung over a stage that can set something"
        );
    }
}

/// R438's sixth report (cc@letibot-d5d): `A=… sh scripts/x.sh -p a … | tail && A=… sh scripts/x.sh
/// -p b … | tail` - the SAME script run twice with different arguments - was refused the session rung
/// because `pinned_script` asked for EXACTLY one script stage. That demand was never the safety half:
/// the pin is the file's BYTES and the arguments are deliberately not part of it, so a second run of
/// the same file is one act repeated, and the answer the operator gives covers the whole line. Two
/// DIFFERENT scripts stay a second act nobody was asked about - the test after this one.
#[test]
fn the_same_script_run_twice_on_one_line_is_pinned_as_one_run() {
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

    let script = one_script(
        "scripts/clippy-gate.sh",
        "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
    );
    let call = json!({"command": "CARGO_TARGET_DIR=/w/target sh scripts/clippy-gate.sh -p letibot-tools --all-targets 2>&1 | tail -4 && CARGO_TARGET_DIR=/w/target sh scripts/clippy-gate.sh -p letibot-codegen 2>&1 | tail -4"});
    let req = g.request_for(&bash_script_at(&call, "s#1", std::slice::from_ref(&script)));
    assert!(
        req.options.iter().any(|o| o.id == "allow_session"),
        "one script run twice was still refused the session rung: {:?}",
        req.options_note
    );

    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#1", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let taken = g.grants().first().expect("a grant was taken").clone();
    // ONE pin for the two runs - the same file at the same bytes is one promise, and two coverage
    // rows would read to an operator as two files agreed to.
    let pins: Vec<&crate::grant::ScriptPin> = taken
        .coverage
        .iter()
        .filter_map(|c| c.script.as_ref())
        .collect();
    assert_eq!(
        pins.len(),
        1,
        "the repeated run made {} pins instead of one",
        pins.len()
    );
    assert!(
        pins[0].path.ends_with("scripts/clippy-gate.sh"),
        "pinned to the wrong file: {}",
        pins[0].path
    );

    // And the line the child runs on every commit comes back unasked.
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#2", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same script run twice asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// The half of the new rule that must NOT move: two DIFFERENT scripts on one line. The pin is one
/// file at one digest, so a grant taken on that card would speak for a second file the operator was
/// never shown - and the digest cannot help, because the second script's bytes are not in it. A line
/// that runs two scripts keeps asking, however quiet the second one looks.
#[test]
fn two_different_scripts_on_one_line_keep_asking() {
    let mut g = AdjudicatedGate::closed()
        .with_mode(crate::mode::Mode::WRITES_ALLOWED)
        .with_surroundings(pinned());
    for command in [
        "sh scripts/a.sh -p letibot-tools 2>&1 | tail -4 && sh scripts/b.sh -p letibot-codegen 2>&1 | tail -4",
        "cd /w && sh scripts/a.sh && sh scripts/b.sh",
        // A box fact and a `tail` on either side change nothing about the count.
        "nproc; sh scripts/a.sh 2>&1 | tail && sh scripts/b.sh 2>&1 | tail",
    ] {
        let call = json!({"command": command});
        let scripts = [
            one_script("scripts/a.sh", "#!/bin/sh\nexec cargo clippy \"$@\"\n"),
            one_script("scripts/b.sh", "#!/bin/sh\nexec cargo test \"$@\"\n"),
        ];
        let req = g.request_for(&bash_script_at(&call, "s#1", &scripts));
        assert!(
            !req.options.iter().any(|o| o.id == "allow_session"),
            "{command} was offered the session rung over a second script the card cannot pin"
        );
    }

    // The same FILE under two spellings is two names. The pin - and the digest lookup that feeds it -
    // is keyed on the path as spelled, so this asks again rather than pinning a file under a name the
    // card did not show. Narrower than the truth on purpose, and this is the line that says so: a
    // later change to canonicalise paths should have to come and edit this.
    let call = json!({"command": "sh scripts/a.sh && sh ./scripts/a.sh"});
    let scripts = [
        one_script("scripts/a.sh", "#!/bin/sh\nexec cargo clippy \"$@\"\n"),
        one_script("./scripts/a.sh", "#!/bin/sh\nexec cargo clippy \"$@\"\n"),
    ];
    let req = g.request_for(&bash_script_at(&call, "s#2", &scripts));
    assert!(
        !req.options.iter().any(|o| o.id == "allow_session"),
        "the same file under two spellings was offered the session rung"
    );
}

/// R438's seventh report (cc@letibot-d5d): `sh scripts/clippy-gate.sh … > /tmp/…/x.log 2>&1; echo
/// "exit=$?"` lost the pin, although the same line without the status echo was granted. The trailing
/// `echo` was a stage the bystander test did not know, so the line lost its pin and came back as a
/// runner. It is not a second act: the gate writes the shell's own numbers out as `0` before it reads
/// (`intent::parameters`), so what the echo holds is plain text - and this is the documented way to
/// run a verdict through a pipe at all, since a pipeline's exit is its LAST stage.
#[test]
fn the_pin_survives_a_status_echo_after_the_run() {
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

    let script = one_script(
        "scripts/clippy-gate.sh",
        "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
    );
    for command in [
        // The reported line; the same run with no file; and `printf` of both status values.
        "sh scripts/clippy-gate.sh -p letibot-tools --all-targets -- -D warnings > /tmp/claude-1000/x.log 2>&1; echo \"exit=$?\"",
        "sh scripts/clippy-gate.sh -p letibot-tools --all-targets 2>&1 | tail -4; echo \"exit=$?\"",
        "sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4; printf \"exit=%s pipe=%s\\n\" \"$?\" \"${PIPESTATUS[0]}\"",
    ] {
        let call = json!({"command": command});
        let req = g.request_for(&bash_script_at(&call, "s#1", std::slice::from_ref(&script)));
        assert!(
            req.options.iter().any(|o| o.id == "allow_session"),
            "{command} was refused the session rung: {:?}",
            req.options_note
        );
    }

    let call = json!({"command": "sh scripts/clippy-gate.sh -p letibot-tools --all-targets -- -D warnings > /tmp/claude-1000/x.log 2>&1; echo \"exit=$?\""});
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#1", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let taken = g.grants().first().expect("a grant was taken").clone();
    let pin = taken.coverage[0]
        .script
        .clone()
        .expect("the grant carries the script pin");
    assert!(
        pin.path.ends_with("scripts/clippy-gate.sh"),
        "pinned to the wrong file: {}",
        pin.path
    );
    assert!(matches!(
        g.admit(&bash_script_at(&call, "s#2", std::slice::from_ref(&script))),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the same line with its status echo asked the operator a second time"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );
}

/// The two spellings of the same verb that are NOT bystanders, and they are why the name alone is not
/// the answer: an `echo` with a file redirection is a WRITE (the classifier sees it - a `> ~/.bashrc`
/// comes back `write_file` in the home region), and an `echo` holding a word nobody could read is not
/// plain text. Neither is excused behind the script's back.
#[test]
fn an_echo_that_writes_a_file_or_holds_an_unread_word_is_not_a_bystander() {
    let mut g = AdjudicatedGate::closed()
        .with_mode(crate::mode::Mode::WRITES_ALLOWED)
        .with_surroundings(pinned());
    let script = one_script(
        "scripts/clippy-gate.sh",
        "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
    );
    for command in [
        "sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4; echo pwned > /tmp/claude-1000/status.txt",
        "sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4; printf '%s\\n' pwned >> /home/dead/.bashrc",
        "sh scripts/clippy-gate.sh -p letibot-tools 2>&1 | tail -4; echo \"$SECRET\"",
    ] {
        let call = json!({"command": command});
        let req = g.request_for(&bash_script_at(&call, "s#1", std::slice::from_ref(&script)));
        assert!(
            !req.options.iter().any(|o| o.id == "allow_session"),
            "{command} was offered the session rung over an echo that is not a status line"
        );
    }
}

/// The class is the half of the pair that says what was approved, so equality on it is what stops
/// a read's approval admitting a write.
#[test]
fn a_seeded_shape_does_not_admit_a_different_class() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let a = asked.clone();
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        move |req: &AdjudicationRequest| {
            a.fetch_add(1, Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                "allow_once",
                "human:test",
                "yes",
            ))
        },
    )))
    .with_surroundings(pinned());

    // Exec: a read of something that is not the session's is never clause 4, and automode's
    // ownership screen refuses it, so the shape cache is the only thing that could settle it.
    let cmd = "sed -n 1p /home/dead/b.rs";
    let shape = crate::adjudicate::shape_of(&crate::intent::Baseline::of_command(cmd, &pinned()))
        .expect("a command has a shape");

    // Seeded at a class this call is not: read, off the project, irreversible.
    let wrong = ActionClass {
        access: Access::Read,
        scope: EffectScope::External,
        reversibility: Reversibility::Irreversible,
        cost: Cost::Metered,
    };
    assert_eq!(g.seed_shapes([(shape, wrong.to_string())]), 1);

    let _ = g.admit(&bash_at(&json!({ "command": cmd }), "s#1"));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "a shape seeded at another class settled this call"
    );
}

/// A class that cannot be read back is dropped rather than guessed at, so the next call of that
/// shape asks.
#[test]
fn an_unreadable_seeded_class_is_dropped_rather_than_guessed() {
    let mut g = AdjudicatedGate::closed();
    assert_eq!(
        g.seed_shapes([("grep -n <arg>".to_string(), "nonsense".to_string())]),
        0
    );
    assert_eq!(
        g.seed_shapes([("grep -n <arg>".to_string(), "read,host_project".to_string())]),
        0,
        "a class missing two of its four facts was accepted"
    );
}

/// A class that did not round-trip would silently stop matching after a restart, which reads as
/// "the cache does not work" rather than as a bug.
#[test]
fn a_class_reads_back_as_what_was_written() {
    for access in [
        Access::Read,
        Access::Write,
        Access::Exec,
        Access::Network,
        Access::Session,
    ] {
        for scope in [
            EffectScope::InRun,
            EffectScope::HostProject,
            EffectScope::HostOther,
            EffectScope::External,
        ] {
            for reversibility in [Reversibility::Reversible, Reversibility::Irreversible] {
                for cost in [Cost::Free, Cost::Metered] {
                    let c = ActionClass {
                        access,
                        scope,
                        reversibility,
                        cost,
                    };
                    assert_eq!(ActionClass::parse(&c.to_string()), Some(c));
                }
            }
        }
    }
}

/// A gate that learned from its own answers would widen one slightly-different call at a time, so
/// an admit nobody was consulted about records no shape.
#[test]
fn the_gates_own_admits_do_not_become_approved_shapes() {
    let mut g = AdjudicatedGate::closed().with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let args = json!({"command": "grep -n x /w/a.rs"});
    // `writes-allowed` admits a read unasked, so nothing is learned from it.
    let _ = g.admit(&bash_at(&args, "s#1"));
    assert!(
        g.approved_shapes.is_empty(),
        "the gate learned a shape from its own answer: {:?}",
        g.approved_shapes
    );
}

/// The standing grants go with the old point, because they were answers to questions asked under
/// it.
#[test]
fn a_gate_moves_to_a_new_point_and_leaves_its_grants_behind() {
    use crate::mode::Mode;
    use crate::runtime::Gate;

    // A person who allows everything for the session, so a grant gets taken.
    struct Session;
    impl Adjudicator for Session {
        fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
            AdjudicationDecision::selected(
                req,
                "allow_session",
                "human:test",
                "yes, for the session",
            )
        }
        fn describe(&self) -> String {
            "test".into()
        }
    }
    let mut g = AdjudicatedGate::new(Box::new(Session)).with_mode(Mode::WRITES_ALLOWED);
    let args = serde_json::json!({"path": "/home/dead/Projects/letibot/notes.md"});
    let call = GateCall {
        name: "web_search",
        access: Access::Network,
        args: &serde_json::json!({"query": "x"}),
        turn_id: "t1",
        call_id: "c1",
        workspace: "/home/dead/Projects/letibot",
        target_exists: None,
        scripts: &[],
        preview: &[],
    };
    assert!(matches!(g.admit(&call), GateDecision::Admit));
    assert_eq!(
        g.grants().len(),
        1,
        "a session grant was taken under writes-allowed"
    );

    // Move to always-ask: the grant does not survive the point it was taken at.
    let dropped = g.set_mode(Mode::ALWAYS_ASK).expect("the gate moves");
    assert_eq!(dropped, 1);
    assert!(g.grants().is_empty());
    assert_eq!(g.mode().name, "always-ask");

    // The new point is the one deciding: a write that writes-allowed admits unasked now reaches
    // the adjudicator, and what stands afterwards is the new point's grant, not the old one.
    let write = GateCall {
        name: "write",
        access: Access::Write,
        args: &args,
        turn_id: "t1",
        call_id: "c2",
        workspace: "/home/dead/Projects/letibot",
        target_exists: Some(true),
        scripts: &[],
        preview: &[],
    };
    // A point whose grants are `Once` records nothing, so the second move is to one
    // that grants for the session: what stands afterwards is that point's answer, and not the
    // answer taken at the point the gate has left.
    let mut session = Mode::ALWAYS_ASK;
    session.grants = crate::mode::GrantScope::Session;
    g.set_mode(session).expect("the gate moves");
    let _ = g.admit(&write);
    assert_eq!(
        g.grants().len(),
        1,
        "the grant on the books is the one the new point took, not the one the \
             old point did"
    );
}

/// At `automode` the model's answer is the decision; asking the person anyway would be
/// `supervised` under another name. The always-ask exemption is asserted beside the admit so the
/// two cannot drift apart.
#[test]
fn at_automode_the_models_admit_is_the_decision_and_always_ask_still_asks() {
    use crate::authorise::{AuthorisationTrail, OracleAnswer, Widening};
    use crate::mode::Mode;

    /// An oracle that authorises everything it is allowed to be asked about.
    struct Yes;
    impl crate::authorise::AuthorisationOracle for Yes {
        fn authorised(&self, brief: &mut crate::authorise::ModelBrief) -> OracleAnswer {
            // The witness is the proof, and taking it is how an oracle widens.
            let Some(w) = brief.adjudicable() else {
                return OracleAnswer::Unsure {
                    why: "no witness".into(),
                    kind: UnsureKind::CouldNotDecide,
                };
            };
            OracleAnswer::Authorised(Widening::new(
                w,
                brief.request_id.clone(),
                vec![0],
                "the operator asked for exactly this",
            ))
        }
        fn describe(&self) -> String {
            "test oracle".into()
        }
    }

    /// A person who refuses: an admit below can only have come from the model.
    struct Refuses;
    impl Adjudicator for Refuses {
        fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
            AdjudicationDecision::selected(req, "deny", "human:test", "the person said no")
        }
        fn describe(&self) -> String {
            "a person who refuses".into()
        }
    }

    let gate = || {
        AdjudicatedGate::new(Box::new(Refuses))
            .with_mode(Mode::AUTO)
            .with_advisor(std::sync::Arc::new(crate::ModelAdjudicator::new(
                Box::new(Yes),
                |_req: &AdjudicationRequest| {
                    crate::intent::Baseline::of_command("touch /tmp/x", &Default::default())
                },
            )))
            .start_supervised(true)
            .with_trail_source(|_call: &GateCall<'_>| AuthorisationTrail {
                utterances: vec![crate::authorise::Utterance {
                    speaker: crate::authorise::Speaker::Operator,
                    text: "make that file".into(),
                    clipped: false,
                    turns_ago: 0,
                    seconds_ago: Some(5),
                }],
                provenance: crate::authorise::TrailProvenance::Scanned {
                    messages_scanned: 1,
                    operator_messages: 1,
                },
            })
    };

    let args = serde_json::json!({"path": "/home/dead/Projects/letibot/notes.md"});
    let mut g = gate();
    let d = g.admit(&GateCall {
        name: "write",
        access: Access::Write,
        args: &args,
        turn_id: "t1",
        call_id: "c1",
        workspace: "/home/dead/Projects/letibot",
        target_exists: Some(true),
        scripts: &[],
        preview: &[],
    });
    assert!(
        matches!(d, GateDecision::Admit),
        "the model authorised it and the person was asked anyway: {d:?}"
    );

    // The always-ask list still reaches the person, so the point has not become allow-all by
    // another route.
    let secret = serde_json::json!({"path": "/home/dead/.ssh/id_rsa"});
    let mut g = gate();
    let d = g.admit(&GateCall {
        name: "write",
        access: Access::Write,
        args: &secret,
        turn_id: "t1",
        call_id: "c2",
        workspace: "/home/dead/Projects/letibot",
        target_exists: Some(true),
        scripts: &[],
        preview: &[],
    });
    assert!(
        !matches!(d, GateDecision::Admit),
        "an always-ask action was settled by the model: {d:?}"
    );
}

/// A `bash` call is about its command: without it in the list, every exec permission read as a
/// call that names nothing, on the one tool whose whole argument is the thing being decided.
#[test]
fn the_thing_a_call_is_about_includes_a_shell_command() {
    use serde_json::json;
    assert_eq!(
        super::target_of(&json!({"command": "cargo test -p letibot-tools"})),
        "cargo test -p letibot-tools"
    );
    // Still the most concrete argument first for the file tools.
    assert_eq!(
        super::target_of(&json!({"path": "src/main.rs"})),
        "src/main.rs"
    );
    // A call that genuinely names nothing says so rather than borrowing a word.
    assert_eq!(
        super::target_of(&json!({"limit": 5})),
        "<no target argument>"
    );
}

/// The daemon's banner is computed from this, so a gate that answered vaguely would put a vague
/// sentence in front of the operator.
#[test]
fn a_gate_says_who_is_adjudicating_or_that_nobody_is() {
    use crate::runtime::{Gate, NoBoundary};
    assert!(
        NoBoundary.describe().starts_with("none"),
        "the default must name the absence: {}",
        NoBoundary.describe()
    );
    let gate = AdjudicatedGate::new(Box::new(NoAdjudicator));
    assert_eq!(gate.describe(), NoAdjudicator.describe());
}

/// A move to `read-only` leaves the seated tools in place, so the gate refuses what the point does
/// not seat: an allow rule written for `bash` must not run it after the move.
#[test]
fn permission_allow_outlives_a_move_to_read_only() {
    use crate::runtime::Gate;
    let mut g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        |req: &AdjudicationRequest| {
            Some(AdjudicationDecision::selected(
                req,
                "allow_once",
                "human:test",
                "yes",
            ))
        },
    )))
    .with_mode(crate::mode::Mode::AUTO)
    .with_permission(vec![crate::permission::Rule::new(
        "bash",
        "*",
        crate::permission::Action::Allow,
    )])
    .with_surroundings(pinned());
    let args = serde_json::json!({"command": "touch /w/x"});
    assert!(matches!(
        g.admit(&bash_at(&args, "s#1")),
        GateDecision::Admit
    ));
    g.set_mode(crate::mode::Mode::READ_ONLY)
        .expect("the gate moves");
    assert!(
        !matches!(g.admit(&bash_at(&args, "s#2")), GateDecision::Admit),
        "an allow rule ran bash after the move to read-only"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:mode")
    );
}

fn counting(
    option: &'static str,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    AdjudicatedGate,
) {
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let a = asked.clone();
    let g = AdjudicatedGate::new(Box::new(AskAdjudicator::new(
        "human:test",
        move |req: &AdjudicationRequest| {
            a.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(AdjudicationDecision::selected(
                req,
                option,
                "human:test",
                "yes",
            ))
        },
    )))
    .with_surroundings(pinned());
    (asked, g)
}

/// The shape holes a `-c` body, so remembering it would admit any later program. "Allow this
/// one" covers the call answered, and "for the session" never stands in for a different body.
#[test]
fn an_inline_program_approval_admits_a_different_body() {
    use std::sync::atomic::Ordering;
    for (mode, option) in [
        (crate::mode::Mode::WRITES_ALLOWED, "allow_once"),
        (crate::mode::Mode::ALWAYS_ASK, "allow_once"),
        (crate::mode::Mode::WRITES_ALLOWED, "allow_session"),
    ] {
        let (asked, g) = counting(option);
        let mut g = g.with_mode(mode);
        let first = json!({"command": "python3 -c 'print(1)'"});
        let _ = g.admit(&bash_at(&first, "s#1"));
        let other = json!({"command": "python3 -c 'import os;os.system(\"rm -rf /w/src\")'"});
        let _ = g.admit(&bash_at(&other, "s#2"));
        assert_eq!(
            asked.load(Ordering::Relaxed),
            2,
            "{option} at {} admitted a different body",
            mode.name
        );
        assert_ne!(
            g.log.last().map(|r| r.decision.by.as_str()),
            Some("gate:shape")
        );
    }
}

/// A shape is a session answer at a session point, so a move to a point whose grants are once
/// forgets every shape, seeded ones included.
#[test]
fn set_mode_to_always_ask_forgets_approved_shapes() {
    use crate::runtime::Gate;
    use std::sync::atomic::Ordering;
    let (asked, g) = counting("allow_once");
    let mut g = g.with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let args = json!({"command": "mkdir -p /w/build/x"});
    let seen = g.request_for(&bash_at(&args, "s#0"));
    assert_eq!(
        g.seed_shapes([(seen.shape.clone().expect("a shape"), seen.class.to_string())]),
        1
    );
    let _ = g.admit(&bash_at(&args, "s#1"));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        0,
        "the seeded shape must settle first"
    );

    g.set_mode(crate::mode::Mode::ALWAYS_ASK)
        .expect("the gate moves");
    let again = json!({"command": "mkdir -p /w/build/y"});
    let _ = g.admit(&bash_at(&again, "s#2"));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "a shape outlived the move to always-ask"
    );

    // And moving back does not bring it back.
    g.set_mode(crate::mode::Mode::WRITES_ALLOWED)
        .expect("the gate moves");
    let _ = g.admit(&bash_at(&again, "s#3"));
    assert_eq!(asked.load(Ordering::Relaxed), 2);
}

/// A compound line is one card and several programs: the session rung names every one of them, and
/// the grant it writes covers a later call only when every program that call runs is among them.
#[test]
fn a_grant_over_a_compound_line_names_every_program_and_covers_only_those() {
    use std::sync::atomic::Ordering;
    let (asked, g) = counting("allow_session");
    let mut g = g.with_mode(crate::mode::Mode::WRITES_ALLOWED);
    let compound = json!({"command": "cat /etc/hosts; ip neigh; head -3 /etc/hostname"});

    // The label the card draws, read off the request the gate builds for the change.
    let req = g.request_for(&bash_at(&compound, "s#0"));
    let rung = req
        .options
        .iter()
        .find(|o| o.id == "allow_session")
        .expect("the session rung");
    assert!(
        rung.label.contains("cat, ip, head"),
        "the rung names the first program only: {:?}",
        rung.label
    );

    assert!(matches!(
        g.admit(&bash_at(&compound, "s#1")),
        GateDecision::Admit
    ));
    assert_eq!(asked.load(Ordering::Relaxed), 1);

    // One of the three, alone, is covered: it is a program this grant names.
    let one = json!({"command": "head -1 /etc/hostname"});
    assert!(matches!(
        g.admit(&bash_at(&one, "s#2")),
        GateDecision::Admit
    ));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "`head` alone was asked again"
    );
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("gate:session-grant")
    );

    // A program the card never named is not covered, however it was spelled.
    let other = json!({"command": "sort /etc/hostname"});
    let _ = g.admit(&bash_at(&other, "s#3"));
    assert_eq!(
        asked.load(Ordering::Relaxed),
        2,
        "a grant over `cat, ip, head` covered `sort`"
    );
}
