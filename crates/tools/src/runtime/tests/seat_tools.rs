//! Every message that names a tool must name one the seat it is shown to actually holds (R513,
//! mac1 #4520).
//!
//! The measurement behind it: over 48 hours the Mac's store held 24 coder and 12 reviewer children,
//! every one of them with `bash` and not one with `job_output`, `job_wait`, `job_kill`, `job_list`
//! or `monitor` - while `bash`'s own description, the `STILL_RUNNING` body, the gate's own-job-poll
//! refusal and the process-predicate refusal all told them to call those verbs. A child read "I do
//! not have `job_kill` in my tool list" off its own prompt and went looking for a pid to signal.
//!
//! Two claims here, and they are different:
//!
//! 1. Every role that lists `bash` also lists the verbs `bash`'s own text names
//!    ([`BESIDE_BASH`]) - the structural half, which is what makes the static descriptions
//!    (`bash`'s schema is one string for every seat) true wherever it is seated.
//! 2. Every message this build composes around a job names only what that seat holds, and a seat
//!    that holds none of the verbs is told the fallback instead - the wording half, which is what
//!    covers a seat narrowed below its role by a skill's `allowed-tools` or a downgrade.

use super::*;
use crate::runtime::BESIDE_BASH;

/// A tool name a message in this crate may spell in backticks. Fixed rather than derived from a
/// registry: the question is what the text NAMES, and a name this list has never heard of is a
/// tool nobody seats.
const MENTIONABLE: &[&str] = &[
    "bash",
    "edit",
    "fanout",
    "glob",
    "grep",
    "hosts",
    "job_extend",
    "job_kill",
    "job_list",
    "job_output",
    "job_resume",
    "job_wait",
    "monitor",
    "notes",
    "pkill",
    "ps",
    "read",
    "read_spill",
    "recall",
    "scenario",
    "screen",
    "task",
    "task_message",
    "task_model",
    "task_resume",
    "task_result",
    "task_start",
    "transcript",
    "write",
];

/// Every role this build's table holds, by the name it is seated under.
fn roles() -> Vec<(&'static str, crate::runtime::Role)> {
    use crate::runtime::roles;
    vec![
        ("orchestrator", roles::orchestrator()),
        ("m1_orchestrator", roles::m1_orchestrator()),
        ("coder", roles::coder()),
        ("m2_coder", roles::m2_coder()),
        ("m2_runner", roles::m2_runner()),
        ("gatekeeper", roles::gatekeeper()),
        ("leticode", roles::leticode()),
        ("review_queue", roles::review_queue()),
        ("researcher", roles::m3_researcher()),
        ("planner", roles::planner()),
        ("notes_keeper", roles::notes_keeper()),
        ("shadow", roles::shadow()),
    ]
}

/// The tools a message names, in backticks and in the vocabulary above.
fn named(text: &str) -> Vec<&'static str> {
    MENTIONABLE
        .iter()
        .copied()
        .filter(|name| text.contains(&format!("`{name}")))
        .collect()
}

/// Claim 1: a role that can run a command can follow up what it starts - `bash` never travels
/// without the job verbs its own text tells the model to call. The converse is NOT the rule: a seat
/// refused a shell keeps them, because they read and shape output it may still be shown (its own
/// from an earlier open, a child's), which `crates/harnessd/tests/wired.rs` pins for the runner.
#[test]
fn every_role_with_bash_holds_the_job_verbs_beside_it() {
    for (name, role) in roles() {
        let has_bash = role.tools.iter().any(|t| t == "bash");
        if !has_bash {
            continue;
        }
        for verb in BESIDE_BASH {
            assert!(
                role.tools.iter().any(|t| t == verb),
                "role `{name}` lists `bash` and not `{verb}`: a seat that can start a job must be \
                 able to look at it (R513)"
            );
        }
    }
    // And the coder child - the seat the report measured - holds every verb it was missing.
    let coder = crate::runtime::roles::m2_coder();
    for verb in [
        "job_output",
        "job_wait",
        "job_kill",
        "monitor",
        "job_list",
        "job_extend",
        "job_resume",
    ] {
        assert!(
            coder.tools.iter().any(|t| t == verb),
            "a coder child holds `{verb}` (R513)"
        );
    }
    // The three that left its table to make room, said here so a re-add is a red test rather
    // than a ceiling nobody noticed.
    for gone in ["hosts", "task_model", "task_resume"] {
        assert!(
            !coder.tools.iter().any(|t| t == gone),
            "`{gone}` was dropped from the coder child's table by R513 and is back"
        );
    }
    assert!(
        coder.tools.len() <= coder.max_tools,
        "a coder child is over its own ceiling: {} of {}",
        coder.tools.len(),
        coder.max_tools
    );
    assert_eq!(
        coder.max_tools, 22,
        "the ceiling R513 raised, and `todo_read` one further"
    );
}

/// Claim 2, for the messages this crate composes: rendered for every role, each names only tools
/// that role holds - and a seat that holds none gets the fallback, which names none.
#[test]
fn every_message_names_only_tools_the_seat_holds() {
    use crate::exec::predicate::{Hazard, HazardKind, Intent, Predicate};

    fn hazard(intent: Intent) -> Hazard {
        Hazard {
            kind: HazardKind::Managed,
            predicate: Predicate {
                tool: "pgrep".into(),
                pattern: "harnessd".into(),
                full_cmdline: true,
                remote: false,
                intent,
            },
            witnesses: Vec::new(),
        }
    }

    for (name, role) in roles() {
        let seat = Seat::of_names(role.tools.iter().map(String::as_str));
        let mut said: Vec<(&str, String)> = vec![
            ("look", seat.look("j41")),
            ("stop", seat.stop("j41")),
            ("wait", seat.wait("j41")),
            (
                "own-job-poll",
                crate::adjudicate::own_job_poll_why(
                    "sleep 90; tail -5 /tmp/spill/job-j41.out",
                    "j41",
                    seat,
                ),
            ),
            (
                "refusal-kill",
                crate::exec::predicate::remedy(&[hazard(Intent::Kill)], seat),
            ),
            (
                "refusal-wait",
                crate::exec::predicate::remedy(&[hazard(Intent::Wait)], seat),
            ),
        ];
        // The one description that is the same string for every seat, and is a promise about what
        // the seat can call next: the structural claim above is what keeps it true.
        if role.tools.iter().any(|t| t == "bash") {
            let schema = crate::runtime::Tool::schema(&crate::builtins::bash::Bash::default());
            said.push(("bash-description", schema.description.clone()));
            said.push(("bash-parameters", schema.parameters.to_string()));
        }
        for (label, text) in said {
            for tool in named(&text) {
                assert!(
                    role.tools.iter().any(|t| t == tool),
                    "role `{name}`: the `{label}` message names `{tool}`, which this seat does not \
                     hold: {text}"
                );
            }
        }
    }
}

/// The other side of the same rule: a seat narrowed below the job verbs (a skill's
/// `allowed-tools`, a downgrade) is told what it can still do, and nothing it cannot.
#[test]
fn a_narrowed_seat_is_told_the_fallback_and_names_nothing_it_lacks() {
    let none = Seat::of_names(std::iter::empty());
    let mut said: Vec<(&str, String)> = vec![
        ("look", none.look("j41")),
        ("stop", none.stop("j41")),
        ("wait", none.wait("j41")),
        (
            "own-job-poll",
            crate::adjudicate::own_job_poll_why(
                "sleep 90; tail -5 /tmp/spill/job-j41.out",
                "j41",
                none,
            ),
        ),
    ];
    let hazard = crate::exec::predicate::Hazard {
        kind: crate::exec::predicate::HazardKind::Managed,
        predicate: crate::exec::predicate::Predicate {
            tool: "pgrep".into(),
            pattern: "harnessd".into(),
            full_cmdline: true,
            remote: false,
            intent: crate::exec::predicate::Intent::Kill,
        },
        witnesses: Vec::new(),
    };
    said.push((
        "refusal-kill",
        crate::exec::predicate::remedy(&[hazard], none),
    ));
    for (label, text) in said {
        assert!(
            named(&text).is_empty(),
            "the `{label}` message names a tool a seat holding none of them does not have: {text}"
        );
        assert!(
            !text.is_empty(),
            "the `{label}` message still says what to do instead: {text}"
        );
    }
    // A seat with the output verb and nothing else reads the job and is not told to kill it.
    let output_only = Seat::of_names(["job_output"]);
    let said = output_only.look("j41");
    assert!(said.contains("`job_output`"), "{said}");
    assert!(!said.contains("`job_kill`"), "{said}");
}
