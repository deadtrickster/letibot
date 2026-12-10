//! A session that waits on its OWN job with a clock of its own, instead of trusting the delivery.
//!
//! The delivery is the harness's job (mac1 #4421): a job started with `background: true` ends the
//! turn and its completion arrives on its own, and `job_wait` blocks on the handle and returns the
//! moment it ends. What a session did instead, some twenty-five times overnight, was run a shell
//! command that sleeps and then reads the job's spill file — and every one of those calls was
//! itself a job, so each one died at the foreground bound with no answer at all, and the next one
//! started the wait again. The rung refuses the shape and names the handle.

use super::*;

/// A nobody's-box spelling of one session's spill directory, as [`crate::lifecycle::session_dirs`]
/// makes it: `<owner root>/tmp/spill`. The process host writes `job-<id>.out` in there.
const SPILL: &str = "/gc/lab2x1/s-1796770647347739879/tmp/spill";

/// Another session's spill, one character of the owner's name away.
const OTHER: &str = "/gc/lab2x1/s-1796771172184004419/tmp/spill";

/// The gate as the opener wires it: the spill it was handed is the backend's answer, and `None`
/// is a placement whose tools run on another box.
fn gate(mode: crate::mode::Mode, spill: Option<String>) -> AdjudicatedGate {
    AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(mode)
        .with_session_spilldir(spill)
}

fn bash(command: &str) -> Value {
    json!({"command": command})
}

/// Whether this call was refused by the poll rung, with the words it was refused with.
fn poll_refusal(g: &AdjudicatedGate) -> Option<String> {
    g.log
        .iter()
        .find_map(|r| (r.decision.by == "gate:own-job-poll").then(|| r.decision.basis.clone()))
}

/// The two shapes from #4421 — a `sleep` beside a read of the job's output, and a loop over it —
/// refused, each naming the job the path carries so the tool that does the waiting takes it.
#[test]
fn a_poll_on_the_sessions_own_job_is_refused_and_names_the_job() {
    for (command, job) in [
        (format!("sleep 90; tail -5 {SPILL}/job-j7988.out"), "j7988"),
        (
            format!("sleep 30; tail -c 2000 {SPILL}/job-j7997.out"),
            "j7997",
        ),
        (
            format!("until test -f {SPILL}/job-j8736.out; do sleep 60; done"),
            "j8736",
        ),
        (
            format!("while ! grep -q Finished {SPILL}/job-j8019.out; do sleep 30; done"),
            "j8019",
        ),
        // The `.raw` and `.status` siblings the detached half writes are that job's too.
        (format!("sleep 60; cat {SPILL}/job-j8034.status"), "j8034"),
    ] {
        let mut g = gate(crate::mode::Mode::AUTO, Some(SPILL.to_string()));
        let d = g.admit(&call("bash", &bash(&command)));
        let why = match &d {
            GateDecision::Refuse { outcome, .. } => match outcome {
                ToolOutcome::Denied { .. } => poll_refusal(&g)
                    .unwrap_or_else(|| panic!("refused, but not by the poll rung: {:?}", g.log)),
                other => panic!("a poll is a decision, not a failure to ask: {other:?}"),
            },
            GateDecision::Admit => panic!("`{command}` waits on its own job and was admitted"),
        };
        assert!(
            why.contains(job),
            "the refusal names the job the wait is on: {why}"
        );
        for tool in ["job_output", "job_wait"] {
            assert!(
                why.contains(tool),
                "the refusal says what to call instead ({tool}): {why}"
            );
        }
    }
}

/// A plain `sleep` is nobody's job: the wait is refused only when the same command also names one
/// of this session's job files, so the call a model makes to pace itself is untouched. The second
/// row is the same read without a wait in it — one look at the output is exactly what `job_output`
/// does, and a gate that refused it would be refusing the thing it tells the model to do instead.
#[test]
fn a_wait_that_touches_no_job_of_this_sessions_is_untouched() {
    for command in [
        "sleep 30".to_string(),
        "sleep 30; echo done".to_string(),
        "sleep 30; tail -5 /var/log/syslog".to_string(),
        // Another session's job file: the path is not in this session's spill directory.
        format!("sleep 90; tail -5 {OTHER}/job-j7988.out"),
        // A file this session made in its own spill that is not a job's output — a log a monitor
        // legitimately tails — is nobody's handle.
        format!("until grep -q done {SPILL}/watch/build.log; do sleep 5; done"),
        // And one component deep only.
        format!("sleep 30; tail -5 {SPILL}/tmux/job-j1.out"),
        format!("tail -5 {SPILL}/job-j7988.out"),
    ] {
        let mut g = gate(crate::mode::Mode::AUTO, Some(SPILL.to_string()));
        g.admit(&call("bash", &bash(&command)));
        assert!(
            poll_refusal(&g).is_none(),
            "`{command}` waits on no job of this session's: {:?}",
            g.log
        );
    }
}

/// The rung holds wherever the session is seated, including `allow-all`: a poll is not a question
/// of what the session is allowed to do, and a card in allow-all is a bug whatever the class.
#[test]
fn the_rung_holds_at_every_point_including_allow_all() {
    let command = format!("sleep 90; tail -5 {SPILL}/job-j7988.out");
    for mode in [
        crate::mode::Mode::ALWAYS_ASK,
        crate::mode::Mode::AUTO,
        crate::mode::Mode::ALLOW_ALL,
    ] {
        let mut g = gate(mode, Some(SPILL.to_string()));
        let d = g.admit(&call("bash", &bash(&command)));
        assert!(
            matches!(d, GateDecision::Refuse { .. }),
            "a poll of the session's own job is refused at {} too: {d:?}",
            mode.name
        );
        assert!(poll_refusal(&g).is_some(), "{}", mode.name);
    }
}

/// With no spill directory handed in — a placement whose tools run on another box, or a harness
/// that never opened one — the rung is inert: a path it cannot place is a path it cannot prove.
#[test]
fn no_spill_directory_means_no_rung() {
    let command = format!("sleep 90; tail -5 {SPILL}/job-j7988.out");
    let mut g = gate(crate::mode::Mode::AUTO, None);
    g.admit(&call("bash", &bash(&command)));
    assert!(
        poll_refusal(&g).is_none(),
        "the gate was never told where this session's jobs spill: {:?}",
        g.log
    );
}
