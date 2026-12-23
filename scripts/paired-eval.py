#!/usr/bin/env python3
"""Paired base-vs-adapter eval: every held-out task on both doors, the same seeds, per-task pairs.

    scripts/paired-eval.py --tasks TASKS.jsonl --base DOOR --adapter DOOR
        (--rollout-cmd TEMPLATE | --replay RESULTS.jsonl) [--attempts K] [--seed S] [--jobs N]
        [--results RESULTS.jsonl] [-o REPORT.json] [--md REPORT.md]

A task is a JSON object with an `id`. The rollout itself is behind `Rollout`: `CommandRollout`
runs `--rollout-cmd` (placeholders {task_id} {task_file} {door} {seed}) and reads one JSON
summary {passed, tool_calls, output_tokens} from its stdout; `ReplayRollout` serves recorded
results. A rollout that errors is the harness's failure, not the model's: its pair is left out
of every count and reported as errored. Results are appended to --results, so a rerun resumes.
"""
import argparse
import concurrent.futures
import dataclasses
import json
import math
import os
import shlex
import subprocess
import sys
import tempfile
import threading

ARMS = ("base", "adapter")


@dataclasses.dataclass
class Result:
    task_id: str
    arm: str
    door: str
    attempt: int
    seed: int
    passed: bool = False
    tool_calls: int = 0
    output_tokens: int = 0
    error: str = ""

    @property
    def ok(self):
        return not self.error


class Rollout:
    """One letibot rollout of one task on one door. The rollout mode is its own package."""

    def run(self, task, door, seed):
        raise NotImplementedError


class CommandRollout(Rollout):
    def __init__(self, template, timeout=None):
        self.template = template
        self.timeout = timeout

    def run(self, task, door, seed):
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as f:
            json.dump(task, f)
            task_file = f.name
        try:
            subs = {"{task_id}": str(task["id"]), "{task_file}": task_file, "{door}": door, "{seed}": str(seed)}
            argv = []
            for a in shlex.split(self.template):
                for k, v in subs.items():
                    a = a.replace(k, v)
                argv.append(a)
            p = subprocess.run(argv, capture_output=True, text=True, timeout=self.timeout)
            if p.returncode != 0:
                return {"error": f"exit {p.returncode}"}
            lines = [line for line in p.stdout.splitlines() if line.strip()]
            return json.loads(lines[-1]) if lines else {"error": "no summary"}
        except subprocess.TimeoutExpired:
            return {"error": "timeout"}
        except (ValueError, KeyError) as e:
            return {"error": f"bad summary: {type(e).__name__}"}
        finally:
            os.unlink(task_file)


class ReplayRollout(Rollout):
    """Recorded summaries keyed by (task_id, door, seed); for tests and re-reports."""

    def __init__(self, rows):
        self.rows = {(r["task_id"], r["door"], r["seed"]): r for r in rows}

    def run(self, task, door, seed):
        return self.rows.get((task["id"], door, seed), {"error": "not recorded"})


def to_result(summary, task_id, arm, door, attempt, seed):
    err = summary.get("error") or ""
    if not err and not isinstance(summary.get("passed"), bool):
        err = "no verdict"
    return Result(
        task_id=task_id, arm=arm, door=door, attempt=attempt, seed=seed,
        passed=bool(summary.get("passed")) and not err,
        tool_calls=int(summary.get("tool_calls") or 0),
        output_tokens=int(summary.get("output_tokens") or 0),
        error=str(err),
    )


def run_all(tasks, rollout, doors, attempts, seed, jobs, done=(), sink=None):
    """Every (task, arm, attempt) not in `done`; both arms of an attempt share its seed."""
    have = {(r.task_id, r.arm, r.attempt) for r in done}
    todo = [
        (t, arm, k)
        for t in tasks
        for k in range(attempts)
        for arm in ARMS
        if (t["id"], arm, k) not in have
    ]
    lock = threading.Lock()
    out = list(done)

    def one(job):
        t, arm, k = job
        door = doors[arm]
        try:
            summary = rollout.run(t, door, seed + k)
        except Exception as e:  # a crashed rollout is the harness's, never the model's
            summary = {"error": f"rollout raised {type(e).__name__}"}
        r = to_result(summary, t["id"], arm, door, k, seed + k)
        with lock:
            out.append(r)
            if sink:
                sink.write(json.dumps(dataclasses.asdict(r)) + "\n")
                sink.flush()

    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, jobs)) as ex:
        list(ex.map(one, todo))
    return out


def mcnemar_exact(b, c):
    """Two-sided exact McNemar p: the binomial(b+c, 1/2) tail at min(b, c), doubled."""
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    tail = sum(math.comb(n, i) for i in range(k + 1)) / 2**n
    return min(1.0, 2 * tail)


def mcnemar_chi2(b, c):
    """Continuity-corrected chi-square statistic; None when there is no discordant pair."""
    if b + c == 0:
        return None
    return (abs(b - c) - 1) ** 2 / (b + c)


def _mean(xs):
    xs = list(xs)
    return sum(xs) / len(xs) if xs else None


def _r(x, n=4):
    return None if x is None else round(x, n)


def report(results, tasks=None):
    ids = [t["id"] for t in tasks] if tasks else sorted({r.task_id for r in results})
    by = {}
    for r in results:
        by[(r.task_id, r.arm, r.attempt)] = r
    attempts = sorted({r.attempt for r in results})
    pairs = {"both": 0, "base_only": 0, "adapter_only": 0, "neither": 0}
    errored = 0
    per_task = []
    for tid in ids:
        row = {"task": tid, "pairs": 0, "errored": 0, "base_pass": 0, "adapter_pass": 0}
        solved = {arm: [] for arm in ARMS}
        for k in attempts:
            b, a = by.get((tid, "base", k)), by.get((tid, "adapter", k))
            if b is None or a is None:
                continue
            if not (b.ok and a.ok):
                row["errored"] += 1
                errored += 1
                continue
            row["pairs"] += 1
            row["base_pass"] += b.passed
            row["adapter_pass"] += a.passed
            key = ("both" if a.passed else "base_only") if b.passed else ("adapter_only" if a.passed else "neither")
            pairs[key] += 1
            for arm, r in (("base", b), ("adapter", a)):
                if r.passed:
                    solved[arm].append(r)
        for arm in ARMS:
            row[f"{arm}_pass_at_1"] = _r(row[f"{arm}_pass"] / row["pairs"]) if row["pairs"] else None
            row[f"{arm}_tool_calls_solved"] = _r(_mean(r.tool_calls for r in solved[arm]), 2)
            row[f"{arm}_output_tokens_solved"] = _r(_mean(r.output_tokens for r in solved[arm]), 1)
        row["both_solved"] = bool(solved["base"] and solved["adapter"])
        per_task.append(row)

    scored = [t for t in per_task if t["pairs"]]
    both = [t for t in per_task if t["both_solved"]]
    b, c = pairs["base_only"], pairs["adapter_only"]
    summary = {
        "tasks": len(ids),
        "tasks_scored": len(scored),
        "attempts": len(attempts),
        "pairs": sum(pairs.values()),
        "errored_pairs": errored,
        "mcnemar": {**pairs, "p_exact": _r(mcnemar_exact(b, c), 6), "chi2_cc": _r(mcnemar_chi2(b, c))},
        "tasks_both_solved": len(both),
    }
    for arm in ARMS:
        summary[f"{arm}_pass_at_1"] = _r(_mean(t[f"{arm}_pass_at_1"] for t in scored))
        summary[f"{arm}_tool_calls_both_solved"] = _r(_mean(t[f"{arm}_tool_calls_solved"] for t in both), 2)
        summary[f"{arm}_output_tokens_both_solved"] = _r(_mean(t[f"{arm}_output_tokens_solved"] for t in both), 1)
    for what in ("tool_calls", "output_tokens"):
        bb, aa = summary[f"base_{what}_both_solved"], summary[f"adapter_{what}_both_solved"]
        summary[f"{what}_delta"] = _r(aa - bb, 2) if both else None
        summary[f"{what}_rel_change"] = _r((aa - bb) / bb) if both and bb else None
        summary[f"{what}_adapter_fewer_tasks"] = sum(
            t[f"adapter_{what}_solved"] < t[f"base_{what}_solved"] for t in both
        )
    if summary["base_pass_at_1"] is not None:
        summary["pass_at_1_delta"] = _r(summary["adapter_pass_at_1"] - summary["base_pass_at_1"])
    return {"summary": summary, "per_task": per_task}


def _f(x):
    if x is None:
        return "-"
    if isinstance(x, float) and x.is_integer():
        return str(int(x))
    return str(x)


def markdown(rep, doors):
    s = {k: v if isinstance(v, dict) else _f(v) for k, v in rep["summary"].items()}
    m = s["mcnemar"]
    lines = [
        f"base `{doors['base']}` vs adapter `{doors['adapter']}` - {s['tasks_scored']}/{s['tasks']} tasks scored,"
        f" {s['pairs']} pairs, {s['errored_pairs']} errored (harness, not counted)",
        "",
        "| | base | adapter | delta |",
        "|---|---:|---:|---:|",
        f"| pass@1 | {s['base_pass_at_1']} | {s['adapter_pass_at_1']} | {s.get('pass_at_1_delta', '-')} |",
        f"| tool calls, both solved ({s['tasks_both_solved']} tasks) | {s['base_tool_calls_both_solved']}"
        f" | {s['adapter_tool_calls_both_solved']} | {s['tool_calls_delta']} |",
        f"| output tokens, both solved | {s['base_output_tokens_both_solved']}"
        f" | {s['adapter_output_tokens_both_solved']} | {s['output_tokens_delta']} |",
        "",
        f"McNemar: both {m['both']}, base only {m['base_only']}, adapter only {m['adapter_only']},"
        f" neither {m['neither']} - exact p {m['p_exact']}",
        "",
        "| task | pairs | base pass | adapter pass | base calls | adapter calls | base out tok | adapter out tok |",
        "|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for t in rep["per_task"]:
        lines.append(
            "| "
            + " | ".join(
                _f(t[k])
                for k in (
                    "task", "pairs", "base_pass", "adapter_pass", "base_tool_calls_solved",
                    "adapter_tool_calls_solved", "base_output_tokens_solved", "adapter_output_tokens_solved",
                )
            )
            + " |"
        )
    return "\n".join(lines) + "\n"


def read_jsonl(path):
    with open(path) as f:
        text = f.read().strip()
    if text.startswith("["):
        return json.loads(text)
    return [json.loads(line) for line in text.splitlines() if line.strip()]


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tasks", required=True)
    ap.add_argument("--base", required=True, help="base model door")
    ap.add_argument("--adapter", required=True, help="adapter model door")
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--rollout-cmd")
    src.add_argument("--replay")
    ap.add_argument("--attempts", type=int, default=1)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--timeout", type=float, help="seconds per rollout")
    ap.add_argument("--results", help="JSONL of results; read to resume, appended to")
    ap.add_argument("-o", "--output")
    ap.add_argument("--md")
    a = ap.parse_args(argv)

    tasks = read_jsonl(a.tasks)
    doors = {"base": a.base, "adapter": a.adapter}
    rollout = CommandRollout(a.rollout_cmd, a.timeout) if a.rollout_cmd else ReplayRollout(read_jsonl(a.replay))
    done = []
    if a.results and os.path.exists(a.results):
        # Errored rollouts are run again; rows for other doors belong to another comparison.
        done = [
            Result(**r)
            for r in read_jsonl(a.results)
            if r.get("door") == doors.get(r.get("arm")) and not r.get("error")
        ]
    sink = open(a.results, "a") if a.results else None
    try:
        results = run_all(tasks, rollout, doors, a.attempts, a.seed, a.jobs, done, sink)
    finally:
        if sink:
            sink.close()
    rep = report(results, tasks)
    rep["doors"] = doors
    text = json.dumps(rep, indent=1)
    if a.output:
        with open(a.output, "w") as f:
            f.write(text + "\n")
    else:
        sys.stdout.write(text + "\n")
    if a.md:
        with open(a.md, "w") as f:
            f.write(markdown(rep, doors))


if __name__ == "__main__":
    main()
