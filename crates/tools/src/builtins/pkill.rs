//! `pkill`: find processes by a pattern, and kill them by pid, never by the pattern. A pattern
//! also matches the shell that ran the command, so listing and killing are two steps and a kill
//! re-checks each pid. A job of this session is never refused: a session may stop what it started.

use std::time::Duration;

use serde_json::Value;

use crate::exec::placed;
use crate::exec::procs::{self, KillRefused, Signal};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

pub struct Pkill;

/// How long `term` is given before the tool reports what is still there.
const GRACE: Duration = Duration::from_secs(2);

impl Tool for Pkill {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "pkill",
            "Find processes of this user by a `pattern` in their command line and \
             kill them BY PID. `action: \"list\"` (the default) shows every match — \
             pid, age, command line — with PROTECTED beside this daemon, its \
             ancestors and the model server, and `job <id>` beside a job of this \
             session (those are always yours to stop). `action: \"kill\"` takes `pids` \
             from that listing and `signal` (`term` default, `int`, `hup`, `kill`), \
             checks each pid still matches the pattern and is not protected, sends \
             the signal, waits two seconds and reports which are gone. The pattern \
             can never match this tool's own process: it is not a shell, and the \
             process evaluating your call is removed before matching. On a placed \
             session the pattern matches the machine the session's tools run on, and \
             the signals go there.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "A substring of the command line (case-sensitive). Required."},
                    "action": {"type": "string", "description": "`list` (default) or `kill`."},
                    "pids": {"type": "array", "items": {"type": "integer"}, "description": "For `kill`: the pids to signal, from the listing."},
                    "signal": {"type": "string", "description": "For `kill`: `term` (default), `int`, `hup`, `kill`."}
                },
                "required": ["pattern"]
            }),
            Access::Exec,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(pattern) = args.get("pattern").and_then(|v| v.as_str()).map(str::trim) else {
            return Invocation::failed(
                "pkill needs a pattern",
                "give `pattern`. Nothing was done.",
            );
        };
        if pattern.is_empty() {
            return Invocation::failed(
                "pkill needs a pattern",
                "an empty pattern matches everything; refused.",
            );
        }
        // This tool answers for the machine the session's tools run on (R452): the local box's
        // `/proc` is the fast path, and a placement's table is read through the placement's own
        // backend - the same door `bash` goes through - so the pattern matches the placed
        // machine's processes and the signals go there. R447 refused a placed session's `pkill`
        // outright, because matching locally would signal processes of the daemon's box that
        // happen to carry the placed host's process name; a host the backend cannot reach still
        // refuses by naming it.
        let placed = ctx.backend.host_label();
        // A placed session's rows are the placed machine's, so this daemon's protected set and
        // this session's job pids - which name processes of the daemon's box - mark nothing
        // there: a mark against a remote row would be a claim about the wrong machine.
        let (protected, jobs) = match &placed {
            None => {
                let host = ctx.backend.processes();
                (
                    host.map(|h| h.protected().into_iter().map(|p| (p.pid, p.why)).collect())
                        .unwrap_or_default(),
                    host.map(|h| {
                        // The leader and every process in the job's scope: a job's children are
                        // the session's own too.
                        h.jobs()
                            .into_iter()
                            .filter(|j| j.state.is_running())
                            .flat_map(|j| {
                                let mut v = vec![(j.pid, j.id.0.clone())];
                                v.extend(
                                    h.job_pids(&j.id)
                                        .unwrap_or_default()
                                        .into_iter()
                                        .map(|p| (p, j.id.0.clone())),
                                );
                                v
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                )
            }
            Some(_) => (Vec::new(), Vec::new()),
        };
        let found = match &placed {
            None => procs::find(pattern, &[]),
            Some(host) => match placed::table(ctx.backend) {
                Ok(all) => procs::matching(&all, pattern),
                Err(why) => {
                    return Invocation::failed(
                        format!("pkill could not read the process table of {host}"),
                        format!(
                            "could not read the process table of {host}: {why}. Nothing was signalled."
                        ),
                    );
                }
            },
        };
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("list");
        match action {
            "list" => Invocation::ok(listing(
                pattern,
                &found,
                &protected,
                &jobs,
                placed.as_deref(),
            )),
            "kill" => {
                let Some(pids) = args.get("pids").and_then(|v| v.as_array()) else {
                    return Invocation::failed(
                        "kill needs `pids`",
                        format!(
                            "name the pids from the listing. Nothing was signalled.\n\n{}",
                            listing(pattern, &found, &protected, &jobs, placed.as_deref())
                        ),
                    );
                };
                let signal = match args.get("signal").and_then(|v| v.as_str()) {
                    None => Signal::Term,
                    Some(s) => match Signal::parse(s) {
                        Some(sig) => sig,
                        None => {
                            return Invocation::failed(
                                format!("`{s}` is not a signal this tool sends"),
                                "there are four: `term`, `int`, `hup`, `kill`. Nothing was signalled.",
                            );
                        }
                    },
                };
                // The placed machine's kill path (R452): the same report, but the pids are the
                // placed machine's - re-checked there before any signal, signalled with the
                // machine's own `kill`, and re-listed there after the grace.
                if let Some(host) = &placed {
                    return placed_kill(ctx, host, pattern, &found, pids, signal);
                }
                let mut report = format!("signal {} for pattern `{pattern}`:\n", signal.as_str());
                let mut sent: Vec<procs::ProcInfo> = Vec::new();
                for v in pids {
                    let Some(pid) = v.as_u64().and_then(|p| u32::try_from(p).ok()) else {
                        report.push_str(&format!("  {v}: not a pid\n"));
                        continue;
                    };
                    let Some(p) = found.iter().find(|p| p.pid == pid) else {
                        report.push_str(&format!(
                            "  {pid}: REFUSED — not among the processes matching `{pattern}` now \
                             (gone, reused, or never in the listing)\n"
                        ));
                        continue;
                    };
                    // A session may always stop what it started, so a job's process is never
                    // refused as protected, whatever port it holds.
                    let own = jobs.iter().any(|(jp, _)| *jp == pid);
                    if !own && let Some((_, why)) = protected.iter().find(|(pp, _)| *pp == pid) {
                        report.push_str(&format!("  {pid}: REFUSED — PROTECTED: {why}\n"));
                        continue;
                    }
                    match procs::kill_exact(p.pid, p.start, signal) {
                        Ok(()) => {
                            report.push_str(&format!(
                                "  {pid}: {} sent ({})\n",
                                signal.as_str(),
                                p.cmdline
                            ));
                            sent.push(p.clone());
                        }
                        Err(KillRefused::Gone) => {
                            report.push_str(&format!("  {pid}: already gone\n"))
                        }
                        Err(KillRefused::Self_) => report
                            .push_str(&format!("  {pid}: REFUSED — this process or an ancestor\n")),
                        Err(KillRefused::Os(e)) => {
                            report.push_str(&format!("  {pid}: not sent — {e}\n"))
                        }
                    }
                }
                if !sent.is_empty() && signal != Signal::Kill {
                    std::thread::sleep(GRACE);
                    let still: Vec<&procs::ProcInfo> = sent
                        .iter()
                        .filter(|p| procs::alive(p.pid, p.start))
                        .collect();
                    if still.is_empty() {
                        report.push_str(&format!(
                            "all {} gone within {:.0}s.\n",
                            sent.len(),
                            GRACE.as_secs_f32()
                        ));
                    } else {
                        report.push_str(&format!(
                            "still running after {:.0}s: {}. That is a reading, not a failure; \
                             `signal: \"kill\"` on those pids if it is not shutting down.\n",
                            GRACE.as_secs_f32(),
                            still
                                .iter()
                                .map(|p| p.pid.to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                } else if !sent.is_empty() {
                    report.push_str(&format!("{} signalled with KILL.\n", sent.len()));
                }
                Invocation::ok(report)
            }
            other => Invocation::failed(
                format!("`{other}` is not a pkill action"),
                "there are two: `list` (the default) and `kill`. Nothing was done.",
            ),
        }
    }
}

fn listing(
    pattern: &str,
    found: &[procs::ProcInfo],
    protected: &[(u32, String)],
    jobs: &[(u32, String)],
    placed: Option<&str>,
) -> String {
    if found.is_empty() {
        return match placed {
            None => format!(
                "no process of this user matches `{pattern}` — not counting this daemon, its \
                 ancestors and pid 1, which are never listed. Another user's processes are not \
                 listed either."
            ),
            Some(host) => format!(
                "no process of this user on {host} matches `{pattern}` — pid 1, zombies and \
                 another user's processes are not listed there."
            ),
        };
    }
    let mut s = format!(
        "{} process(es) match `{pattern}`{} (pid, age, command line):\n",
        found.len(),
        placed.map(|h| format!(" on {h}")).unwrap_or_default()
    );
    for p in found {
        s.push_str(&p.line());
        if let Some((_, job)) = jobs.iter().find(|(jp, _)| *jp == p.pid) {
            s.push_str(&format!("   job `{job}` of this session - yours to stop"));
        } else if let Some((_, why)) = protected.iter().find(|(pp, _)| *pp == p.pid) {
            s.push_str(&format!("   PROTECTED — {why}"));
        }
        s.push('\n');
    }
    s.push_str("To kill: `pkill` again with `action: \"kill\"` and `pids: [...]` from above.");
    s
}

/// The placed machine's kill path (R452): the same report as the local loop above, but every
/// step is a step on that machine - the pids are re-checked there with one `ps -p` before any
/// signal, the signal goes with the machine's own `kill`, and what is still running after the
/// grace is re-listed there. A machine that cannot be reached mid-kill says so per pid: a
/// signal that may have been sent is not "already gone", and a re-check that failed sends
/// nothing at all rather than signalling blind.
fn placed_kill(
    ctx: &InvokeCtx<'_>,
    host: &str,
    pattern: &str,
    found: &[procs::ProcInfo],
    pids: &[Value],
    signal: Signal,
) -> Invocation {
    let mut report = format!(
        "signal {} for pattern `{pattern}` on {host}:\n",
        signal.as_str()
    );
    let mut candidates: Vec<procs::ProcInfo> = Vec::new();
    for v in pids {
        let Some(pid) = v.as_u64().and_then(|p| u32::try_from(p).ok()) else {
            report.push_str(&format!("  {v}: not a pid\n"));
            continue;
        };
        let Some(p) = found.iter().find(|p| p.pid == pid) else {
            report.push_str(&format!(
                "  {pid}: REFUSED — not among the processes matching `{pattern}` now \
                 (gone, reused, or never in the listing)\n"
            ));
            continue;
        };
        if pid <= 1 {
            report.push_str(&format!(
                "  {pid}: REFUSED — pid 1 of that machine is not this session's to signal\n"
            ));
            continue;
        }
        candidates.push(p.clone());
    }
    if candidates.is_empty() {
        report.push_str("no signal was sent.\n");
        return Invocation::ok(report);
    }
    // One re-check over every candidate, where the local loop's `kill_exact` re-checks each pid
    // against its start time just before signalling.
    let handles: Vec<(u32, u64)> = candidates.iter().map(|p| (p.pid, p.start)).collect();
    let alive = match placed::alive_many(ctx.backend, &handles) {
        Ok(alive) => alive,
        Err(why) => {
            report.push_str(&format!(
                "  the re-check of {host}'s table failed, so no signal was sent: {why}\n"
            ));
            return Invocation::ok(report);
        }
    };
    let mut sent: Vec<procs::ProcInfo> = Vec::new();
    for (p, is_alive) in candidates.iter().zip(alive) {
        if !is_alive {
            report.push_str(&format!("  {}: already gone\n", p.pid));
            continue;
        }
        match placed::kill(ctx.backend, p.pid, signal) {
            Ok(()) => {
                report.push_str(&format!(
                    "  {}: {} sent ({})\n",
                    p.pid,
                    signal.as_str(),
                    p.cmdline
                ));
                sent.push(p.clone());
            }
            Err(KillRefused::Gone) => report.push_str(&format!("  {}: already gone\n", p.pid)),
            Err(KillRefused::Self_) => report.push_str(&format!(
                "  {}: REFUSED — pid 1 of that machine is not this session's to signal\n",
                p.pid
            )),
            Err(KillRefused::Os(e)) => report.push_str(&format!("  {}: not sent — {e}\n", p.pid)),
        }
    }
    if !sent.is_empty() && signal != Signal::Kill {
        std::thread::sleep(GRACE);
        let handles: Vec<(u32, u64)> = sent.iter().map(|p| (p.pid, p.start)).collect();
        match placed::alive_many(ctx.backend, &handles) {
            Ok(alive) => {
                let still: Vec<&procs::ProcInfo> = sent
                    .iter()
                    .zip(alive)
                    .filter(|(_, a)| *a)
                    .map(|(p, _)| p)
                    .collect();
                if still.is_empty() {
                    report.push_str(&format!(
                        "all {} gone within {:.0}s.\n",
                        sent.len(),
                        GRACE.as_secs_f32()
                    ));
                } else {
                    report.push_str(&format!(
                        "still running after {:.0}s: {}. That is a reading, not a failure; \
                         `signal: \"kill\"` on those pids if it is not shutting down.\n",
                        GRACE.as_secs_f32(),
                        still
                            .iter()
                            .map(|p| p.pid.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
            Err(why) => {
                report.push_str(&format!(
                    "could not re-read {host}'s table after the grace: {why}. What is still \
                     running is not known.\n"
                ));
            }
        }
    } else if !sent.is_empty() {
        report.push_str(&format!("{} signalled with KILL.\n", sent.len()));
    }
    Invocation::ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;
    use std::process::{Command, Stdio};

    fn run(rt: &mut ToolRuntime, args: &str) -> String {
        rt.invoke(
            "t",
            &ToolCall {
                id: "c".into(),
                name: "pkill".into(),
                arguments: args.into(),
            },
            &mut crate::NullToolSink,
        )
        .payload
    }

    #[test]
    fn the_listing_marks_protected_pids_and_this_sessions_jobs() {
        let p = |pid: u32, cmd: &str| procs::ProcInfo {
            pid,
            ppid: 1,
            start: 0,
            comm: "x".into(),
            cmdline: cmd.into(),
            age: Duration::from_secs(90),
            state: 'S',
            cpu_ticks: 0,
            rss_kb: 0,
        };
        let found = vec![
            p(10, "llama-server --port 8080"),
            p(11, "sleep 30"),
            p(12, "cargo test"),
        ];
        let protected = vec![(
            10,
            "the model server this session talks to, on 127.0.0.1:8080".to_string(),
        )];
        let jobs = vec![(12, "job-7".to_string())];
        let l = listing("s", &found, &protected, &jobs, None);
        assert!(l.contains("3 process(es) match `s`"), "{l}");
        assert!(
            l.contains("PROTECTED — the model server this session talks to"),
            "{l}"
        );
        assert!(
            l.contains("job `job-7` of this session - yours to stop"),
            "{l}"
        );
        assert!(l.contains("     11     1m30s  sleep 30\n"), "{l}");
    }

    #[test]
    fn lists_then_kills_by_pid_and_refuses_what_the_listing_did_not_show() {
        let mut reg = Registry::new();
        reg.register(Box::new(Pkill)).unwrap();
        let d = crate::backend::tempdir::TempDir::new();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut rt = ToolRuntime::new(reg, Box::new(backend)).with_gate(Box::new(Admit));
        let marker = format!("letibot-pkill-tool-{}", std::process::id());
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30; :")
            .arg("letibot-sh")
            .arg(&marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let list = run(&mut rt, &format!(r#"{{"pattern": "{marker}"}}"#));
        assert!(
            list.contains(&format!("1 process(es) match `{marker}`")),
            "{list}"
        );
        assert!(list.contains(&child.id().to_string()), "{list}");
        // A pid not in the listing is refused, whoever it is.
        let refused = run(
            &mut rt,
            &format!(
                r#"{{"pattern": "{marker}", "action": "kill", "pids": [1, {}]}}"#,
                std::process::id()
            ),
        );
        assert!(refused.contains("1: REFUSED — not among"), "{refused}");
        assert!(
            refused.contains(&format!("{}: REFUSED — not among", std::process::id())),
            "{refused}"
        );
        // The listed one dies.
        let killed = run(
            &mut rt,
            &format!(
                r#"{{"pattern": "{marker}", "action": "kill", "pids": [{}]}}"#,
                child.id()
            ),
        );
        assert!(killed.contains("TERM sent"), "{killed}");
        assert!(killed.contains("all 1 gone"), "{killed}");
        let _ = child.wait();
        let again = run(&mut rt, &format!(r#"{{"pattern": "{marker}"}}"#));
        assert!(again.contains("no process of this user matches"), "{again}");
        let bad = run(
            &mut rt,
            r#"{"pattern": "x", "action": "kill", "pids": [2], "signal": "9"}"#,
        );
        assert!(bad.contains("there are four"), "{bad}");
    }

    /// A placed session's `pkill` refuses by the placed host's name (R447): a pattern that
    /// matches a live local process must not reach the local listing, or the signal goes to
    /// the daemon's box instead of the placement.
    #[test]
    fn a_placed_session_is_refused_by_the_hosts_name_and_signals_no_local_process() {
        let mut child = Command::new("sleep")
            .arg("7.4471")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut reg = Registry::new();
        reg.register(Box::new(Pkill)).unwrap();
        let mut rt = ToolRuntime::new(
            reg,
            Box::new(crate::testing::PlacedHost {
                host: "lab1x3 over ssh".into(),
            }),
        )
        .with_gate(Box::new(Admit));
        let payload = run(&mut rt, r#"{"pattern": "sleep 7.4471"}"#);
        child.kill().ok();
        child.wait().ok();
        assert!(
            payload.contains("lab1x3"),
            "the refusal must name the placed host: {payload}"
        );
        assert!(
            payload.contains("Nothing was signalled"),
            "the refusal must say nothing was signalled: {payload}"
        );
        assert!(
            !payload.contains("7.4471") || !payload.contains("1 process(es) match"),
            "the local process listing was reached: {payload}"
        );
    }

    /// R452: a placed session's `pkill` signals the placed machine's pid - the machine's own
    /// `kill` receives it - and the local child with the same marker survives: the signal went
    /// to the machine, not to the daemon's box.
    #[test]
    fn a_placed_session_pkill_signals_the_machines_pid_and_no_local_one() {
        let mut child = Command::new("sleep")
            .arg("7.4471")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut reg = Registry::new();
        reg.register(Box::new(Pkill)).unwrap();
        let machine = std::sync::Arc::new(crate::testing::PlacedMachine::new(
            &["dead 4001 1 S 500 0.0 1000 sleep 7.4471"],
            &[4001],
        ));
        let mut rt = ToolRuntime::new(
            reg,
            Box::new(crate::testing::PlacedRemote {
                host: "lab1x3".into(),
                machine: machine.clone(),
                processes: None,
            }),
        )
        .with_gate(Box::new(Admit));
        let payload = run(
            &mut rt,
            r#"{"pattern": "sleep 7.4471", "action": "kill", "pids": [4001]}"#,
        );
        assert!(
            payload.contains("4001: TERM sent"),
            "the machine's pid was not signalled: {payload}"
        );
        assert!(
            payload.contains("all 1 gone within 2s"),
            "the placed re-check did not report the process gone: {payload}"
        );
        assert_eq!(
            *machine.kills.lock().expect("kills"),
            vec![(4001u32, 15)],
            "the signal went to the machine's pid with TERM, and to nothing else"
        );
        // The local child with the same marker is still running: the signal went to the
        // machine. Checked BEFORE the child is reaped, or it proves nothing.
        assert!(
            child.try_wait().ok().flatten().is_none(),
            "the local process with the same marker was signalled instead of the machine's"
        );
        child.kill().ok();
        child.wait().ok();
    }
}
