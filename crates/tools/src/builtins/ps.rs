//! `ps`: one question over process state, answered without a pipeline.
//! Four shapes, one tool: `pattern` (never matching this process), `pid`, `children_of`, `top`.
//! Read-only; it never signals.

use serde_json::Value;

use crate::exec::placed;
use crate::exec::procs::{self, ProcInfo};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

pub struct Ps;

const DEFAULT_LIMIT: usize = 20;

impl Tool for Ps {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "ps",
            "Processes of this user, as a table: pid, ppid, age, state, CPU%, RSS, \
             command line. One of: `pattern` (a substring of the command line — is X \
             running, since when, with what arguments; never matches this tool's own \
             process, so no `grep -v grep`), `pid` (one process), `children_of` (a \
             pid's children), `top` (`cpu` or `mem`: the busiest, most first). `limit` \
             caps the rows (default 20). Read-only: to signal something use `pkill`, \
             to watch it leave use `monitor`. On a placed session the table is the machine \
             the session's tools run on, read through that machine's own backend.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Substring of the command line or program name (case-sensitive)."},
                    "pid": {"type": "integer", "description": "One process, by pid."},
                    "children_of": {"type": "integer", "description": "The direct children of this pid."},
                    "top": {"type": "string", "enum": ["cpu", "mem"], "description": "Rank every process of this user by CPU or memory."},
                    "limit": {"type": "integer", "description": "At most this many rows (default 20)."}
                }
            }),
            Access::Read,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        // This tool answers for the machine the session's tools run on (R452): the local box's
        // `/proc` is the fast path, and a placement's table is read through the placement's own
        // backend - the same door `bash` goes through - so a host that cannot be reached refuses
        // by naming the host rather than answering from here. R447 refused a placed session's
        // `ps` outright; the report that opened it was a lab1x3 session's `ps` listing lab2x1's
        // darwins, and the answer is the placed machine's table, or the refusal that names it.
        let placed = ctx.backend.host_label();
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_LIMIT);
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
                        h.jobs()
                            .into_iter()
                            .map(|j| (j.pid, j.id.0.clone()))
                            .collect()
                    })
                    .unwrap_or_default(),
                )
            }
            Some(_) => (Vec::new(), Vec::new()),
        };

        let pattern = args.get("pattern").and_then(|v| v.as_str()).map(str::trim);
        let pid = args
            .get("pid")
            .and_then(|v| v.as_u64())
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        let children_of = args
            .get("children_of")
            .and_then(|v| v.as_u64())
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        let top = args.get("top").and_then(|v| v.as_str());

        let (title, mut rows): (String, Vec<ProcInfo>) = match (pattern, pid, children_of, top) {
            (Some(p), _, _, _) if !p.is_empty() => match table_of(ctx) {
                Ok(all) => (
                    format!("processes matching `{p}`{}", on(&placed)),
                    procs::matching(&all, p),
                ),
                Err(inv) => return inv,
            },
            (Some(_), _, _, _) => {
                return Invocation::failed(
                    "ps: an empty pattern matches everything",
                    "give a substring of the command line, or use `top`.",
                );
            }
            (None, Some(pid), _, _) => match read_one(ctx, pid) {
                Err(inv) => return inv,
                Ok(Some(p)) if p.state != 'Z' => (format!("pid {pid}{}", on(&placed)), vec![p]),
                Ok(Some(_)) => {
                    return Invocation::ok(format!(
                        "pid {pid} is a zombie: it has exited and its parent has not reaped it. \
                         It is not running."
                    ));
                }
                Ok(None) => {
                    return Invocation::ok(format!(
                        "no process with pid {pid}{}: it is not running.",
                        on(&placed)
                    ));
                }
            },
            (None, None, Some(parent), _) => match table_of(ctx) {
                Ok(all) => (
                    format!("children of pid {parent}{}", on(&placed)),
                    children(all, parent),
                ),
                Err(inv) => return inv,
            },
            (None, None, None, Some(by)) => match table_of(ctx) {
                Ok(all) => match busiest(all, by) {
                    Ok(all) => (
                        format!(
                            "this user's processes by {by}{}, busiest first",
                            on(&placed)
                        ),
                        all,
                    ),
                    Err(e) => return Invocation::failed(e, String::new()),
                },
                Err(inv) => return inv,
            },
            (None, None, None, None) => {
                return Invocation::failed(
                    "ps needs a question",
                    "give `pattern` (is X running), `pid`, `children_of` or `top` (`cpu` | `mem`). \
                     A bare listing is not a question this tool answers.",
                );
            }
        };

        if rows.is_empty() {
            return Invocation::ok(match &placed {
                None => format!(
                    "no {title} — not counting this daemon, its ancestors and pid 1, which are \
                     never listed, nor another user's processes."
                ),
                Some(_) => format!(
                    "no {title} — pid 1, zombies and another user's processes are never \
                     listed on that machine."
                ),
            });
        }
        let total = rows.len();
        rows.truncate(limit);
        Invocation::ok(table(&title, &rows, total, &protected, &jobs))
    }
}

/// " on <host>" for the placed machine, and nothing on the local box: the titles name the
/// machine the rows are of, because a placed session's table is the placed machine's and not
/// this daemon's (R452).
fn on(placed: &Option<String>) -> String {
    placed
        .as_deref()
        .map(|h| format!(" on {h}"))
        .unwrap_or_default()
}

/// The table the question is answered over: this box's `/proc` on the local fast path, and the
/// placed machine's through its backend on a placement (R452). `Err` is the refusal that names
/// the host - a table that could not be read is not an empty one.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn table_of(ctx: &InvokeCtx<'_>) -> Result<Vec<ProcInfo>, Invocation> {
    match ctx.backend.host_label() {
        None => Ok(procs::all(&[])),
        Some(host) => placed::table(ctx.backend).map_err(|why| unreachable(&host, why)),
    }
}

/// One process, the same seam as [`table_of`]: the local `/proc`, or the placed machine.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn read_one(ctx: &InvokeCtx<'_>, pid: u32) -> Result<Option<ProcInfo>, Invocation> {
    match ctx.backend.host_label() {
        None => Ok(procs::read(pid)),
        Some(host) => placed::read(ctx.backend, pid).map_err(|why| unreachable(&host, why)),
    }
}

/// The refusal R447 owes for a host the backend cannot reach: it names the host, and says
/// nothing was read - the placed machine's table is not this box's, and an unreadable one is
/// not an empty one.
fn unreachable(host: &str, why: String) -> Invocation {
    Invocation::failed(
        format!("ps could not read the process table of {host}"),
        format!("could not read the process table of {host}: {why}. Nothing was read."),
    )
}

/// The rows of `all` whose parent is `parent`.
fn children(mut all: Vec<ProcInfo>, parent: u32) -> Vec<ProcInfo> {
    all.retain(|p| p.ppid == parent);
    all
}

/// `all` by `cpu` or `mem`, busiest first.
fn busiest(mut all: Vec<ProcInfo>, by: &str) -> Result<Vec<ProcInfo>, String> {
    match by {
        "cpu" => all.sort_by(|a, b| {
            b.cpu_percent()
                .partial_cmp(&a.cpu_percent())
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        "mem" => all.sort_by_key(|r| std::cmp::Reverse(r.rss_kb)),
        other => return Err(format!("ps: `top` is `cpu` or `mem`, not `{other}`")),
    }
    Ok(all)
}

fn table(
    title: &str,
    rows: &[ProcInfo],
    total: usize,
    protected: &[(u32, String)],
    jobs: &[(u32, String)],
) -> String {
    let mut s = format!(
        "{total} {title}{}:\n{:>7} {:>7} {:>8} {:>2} {:>6} {:>8}  command\n",
        if rows.len() < total {
            format!(" (first {} shown; raise `limit`)", rows.len())
        } else {
            String::new()
        },
        "pid",
        "ppid",
        "age",
        "st",
        "cpu%",
        "rss"
    );
    for p in rows {
        s.push_str(&format!(
            "{:>7} {:>7} {:>8} {:>2} {:>6.1} {:>8}  {}",
            p.pid,
            p.ppid,
            procs::age_word(p.age),
            p.state,
            p.cpu_percent(),
            rss_word(p.rss_kb),
            if p.cmdline.is_empty() {
                format!("[{}]", p.comm)
            } else {
                one_line(&p.cmdline)
            }
        ));
        if let Some((_, why)) = protected.iter().find(|(pp, _)| *pp == p.pid) {
            s.push_str(&format!("   PROTECTED — {why}"));
        } else if let Some((_, job)) = jobs.iter().find(|(jp, _)| *jp == p.pid) {
            s.push_str(&format!("   job `{job}` of this session"));
        }
        s.push('\n');
    }
    s
}

/// A command line as one table row: an argument may hold newlines or other control bytes, and a
/// row that spans lines breaks the table for whoever reads it.
fn one_line(cmd: &str) -> String {
    cmd.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn rss_word(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1}G", kb as f64 / (1024.0 * 1024.0))
    } else if kb >= 1024 {
        format!("{}M", kb / 1024)
    } else {
        format!("{kb}K")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::{ToolCall, ToolOutcome};

    fn run(args: Value) -> crate::ToolResult {
        let mut reg = Registry::new();
        reg.register(Box::new(Ps)).unwrap();
        let d = crate::backend::tempdir::TempDir::new();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        let rt = ToolRuntime::new(reg, Box::new(backend));
        rt.invoke(
            "t",
            &ToolCall {
                id: "c".into(),
                name: "ps".into(),
                arguments: args.to_string(),
            },
            &mut crate::NullToolSink,
        )
    }

    /// A placed session's `ps` answers for the placed host or not at all (R447): the local
    /// table must not be the answer, so a live local process whose name the pattern would
    /// match is proof the refusal came before any `/proc` read.
    #[test]
    fn a_placed_session_is_refused_by_the_hosts_name_and_reads_no_local_table() {
        let mut child = std::process::Command::new("sleep")
            .arg("7.4471")
            .spawn()
            .expect("sleep");
        let mut reg = Registry::new();
        reg.register(Box::new(Ps)).unwrap();
        let rt = ToolRuntime::new(
            reg,
            Box::new(crate::testing::PlacedHost {
                host: "lab1x3 over ssh".into(),
            }),
        );
        let r = rt.invoke(
            "t",
            &ToolCall {
                id: "c".into(),
                name: "ps".into(),
                arguments: serde_json::json!({"pattern": "sleep 7.4471"}).to_string(),
            },
            &mut crate::NullToolSink,
        );
        child.kill().ok();
        child.wait().ok();
        assert!(
            matches!(r.outcome, ToolOutcome::Failed { .. }),
            "a placed session's ps answered from the local table: {}",
            r.payload
        );
        assert!(
            r.payload.contains("lab1x3"),
            "the refusal must name the placed host: {}",
            r.payload
        );
        assert!(
            !r.payload.contains("sleep 7.4471"),
            "the local process table was read: {}",
            r.payload
        );
    }

    /// R452: a placed session's `ps` answers from the placed machine's table. The same marker
    /// runs on this box and on the machine, and the answer is the machine's row: the pid column
    /// names the machine's pid and never this box's child.
    #[test]
    fn a_placed_session_ps_answers_from_the_machines_table_and_never_from_this_boxes() {
        let mut child = std::process::Command::new("sleep")
            .arg("7.4471")
            .spawn()
            .expect("sleep");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let mut reg = Registry::new();
        reg.register(Box::new(Ps)).unwrap();
        let machine = std::sync::Arc::new(crate::testing::PlacedMachine::new(
            &["dead 4001 1 S 500 0.0 1000 sleep 7.4471"],
            &[],
        ));
        let rt = ToolRuntime::new(
            reg,
            Box::new(crate::testing::PlacedRemote {
                host: "lab1x3".into(),
                machine,
                processes: None,
            }),
        );
        let r = rt.invoke(
            "t",
            &ToolCall {
                id: "c".into(),
                name: "ps".into(),
                arguments: serde_json::json!({"pattern": "sleep 7.4471"}).to_string(),
            },
            &mut crate::NullToolSink,
        );
        child.kill().ok();
        child.wait().ok();
        assert!(
            !matches!(r.outcome, ToolOutcome::Failed { .. }),
            "the placed machine's table was not read: {}",
            r.payload
        );
        assert!(
            r.payload.contains("4001") && r.payload.contains("sleep 7.4471"),
            "the machine's row must be the answer: {}",
            r.payload
        );
        let mine = child.id().to_string();
        assert!(
            r.payload
                .lines()
                .skip(2)
                .all(|l| l.split_whitespace().next() != Some(mine.as_str())),
            "this box's process was listed instead of the machine's: {}",
            r.payload
        );
    }

    #[test]
    fn a_pid_past_u32_names_no_process_instead_of_wrapping_to_init() {
        let r = run(serde_json::json!({"pid": 4_294_967_297u64}));
        assert!(r.payload.contains("no process with pid"), "{}", r.payload);
    }

    #[test]
    fn a_question_is_required_and_the_answer_is_a_table_that_never_lists_this_process() {
        let none = run(serde_json::json!({}));
        assert!(
            none.payload.contains("not a question this tool answers"),
            "{}",
            none.payload
        );

        // A child we can name, then find by pattern, by pid and as a child.
        let mut child = std::process::Command::new("sleep")
            .arg("7.31")
            .spawn()
            .expect("sleep");
        let by_pattern = run(serde_json::json!({"pattern": "sleep 7.31"}));
        assert!(
            by_pattern.payload.contains("sleep 7.31"),
            "{}",
            by_pattern.payload
        );
        assert!(
            by_pattern.payload.contains("cpu%"),
            "{}",
            by_pattern.payload
        );
        let by_pid = run(serde_json::json!({"pid": child.id()}));
        assert!(
            by_pid.payload.contains(&format!("{:>7}", child.id())),
            "{}",
            by_pid.payload
        );
        let kids = run(serde_json::json!({"children_of": std::process::id()}));
        assert!(kids.payload.contains("sleep 7.31"), "{}", kids.payload);
        // The test binary carries the crate's name; it is never a row.
        let me = run(serde_json::json!({"pattern": "letibot"}));
        let mine = std::process::id().to_string();
        assert!(
            me.payload
                .lines()
                .skip(2)
                .all(|l| l.split_whitespace().next() != Some(mine.as_str())),
            "{}",
            me.payload
        );
        child.kill().ok();
        child.wait().ok();
        let gone = run(serde_json::json!({"pid": child.id()}));
        assert!(gone.payload.contains("not running"), "{}", gone.payload);
    }

    fn row(pid: u32, ppid: u32, cmd: &str, secs: u64, ticks: u64, rss_kb: u64) -> ProcInfo {
        ProcInfo {
            pid,
            ppid,
            start: 0,
            comm: cmd.split_whitespace().next().unwrap_or("").to_string(),
            cmdline: cmd.to_string(),
            age: std::time::Duration::from_secs(secs),
            state: 'S',
            cpu_ticks: ticks,
            rss_kb,
        }
    }

    /// The box's table is a fixture: what another process on the box is doing never decides the
    /// answer.
    fn fixture() -> Vec<ProcInfo> {
        vec![
            row(10, 1, "small idle", 100, 1, 1_000),
            row(11, 10, "leticode \"a\nb\" --prompt x", 100, 50_000, 900_000),
            row(12, 10, "busy cpu", 10, 900_000, 2_000),
            row(13, 2, "", 100, 0, 3_000_000),
        ]
    }

    #[test]
    fn top_sorts_a_fixture_table_and_each_row_is_one_line() {
        let by_mem = busiest(fixture(), "mem").unwrap();
        assert_eq!(
            by_mem.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [13, 11, 12, 10]
        );
        let by_cpu = busiest(fixture(), "cpu").unwrap();
        assert_eq!(by_cpu[0].pid, 12, "{by_cpu:?}");
        assert!(
            busiest(fixture(), "disk")
                .unwrap_err()
                .contains("`cpu` or `mem`")
        );
        let shown = &by_mem[..3];
        let t = table(
            "this user's processes by mem, busiest first",
            shown,
            4,
            &[(13, "pid 1's".into())],
            &[(11, "j-1".into())],
        );
        assert!(
            t.starts_with(
                "4 this user's processes by mem, busiest first (first 3 shown; raise `limit`):"
            ),
            "{t}"
        );
        assert_eq!(
            t.lines().count(),
            2 + 3,
            "a header, the columns and one line a row: {t}"
        );
        assert!(t.contains("   PROTECTED — pid 1's"), "{t}");
        assert!(
            t.contains("leticode \"a b\" --prompt x   job `j-1` of this session"),
            "{t}"
        );
        assert!(t.contains("2.9G"), "{t}");
    }

    #[test]
    fn children_are_read_from_the_table() {
        let kids = children(fixture(), 10);
        assert_eq!(kids.iter().map(|p| p.pid).collect::<Vec<_>>(), [11, 12]);
    }

    #[test]
    fn a_command_line_with_newlines_is_one_row() {
        assert_eq!(one_line("leticode \"a\nb\tc\""), "leticode \"a b c\"");
    }
}
