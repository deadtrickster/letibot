#!/usr/bin/env python3
"""One letibot rollout of one verifier task: workspace, one-shot session, verifier, summary.

    rollout.py --task TASK_DIR --repo LETIBOT_REPO --work DIR --proxy URL --records DIR
               [--id ID] [--seed N] [--where host|firecode] [--harnessd PATH] [--model NAME]
               [--budget 30m] [--max-rounds 50] [--window 32768] [--verify-in host|firecode]

The session's model door is the recording proxy, and its id is `r-<ID>`: the proxy files the
sampler's token ids under it. Prints one JSON summary on stdout, the shape paired-eval.py reads
({passed, tool_calls, output_tokens, error}) plus what training needs. A run that says nothing
about the model (no model call, the verifier did not run) carries `unscorable` and `error`.
"""
import argparse
import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
import time
import uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import capture
import tasks as tasklib

DEFAULT_VERIFY = os.path.expanduser("~/letibot-build/adapters-tasks/bin/verify.py")


def sh(*argv, cwd=None, env=None, check=True):
    return subprocess.run(argv, cwd=cwd, env=env, check=check, capture_output=True, text=True)


def prepare_workspace(task, repo, ws):
    """base_commit + test.patch, committed as the start state the verifier restores tests from."""
    os.makedirs(ws)
    sh("git", "init", "-q", ws)
    sh("git", "-C", ws, "fetch", "-q", "--depth", "1", f"file://{os.path.abspath(repo)}", task["base_commit"])
    sh("git", "-C", ws, "checkout", "-q", "--detach", "FETCH_HEAD")
    sh("git", "-C", ws, "apply", os.path.join(task["dir"], "test.patch"))
    for k, v in (("user.name", "rollout"), ("user.email", "rollout@localhost")):
        sh("git", "-C", ws, "config", k, v)
    sh("git", "-C", ws, "add", "-A")
    sh("git", "-C", ws, "commit", "-q", "-m", "task start")
    return sh("git", "-C", ws, "rev-parse", "HEAD").stdout.strip()


def write_config(root, proxy, model, window):
    conf = os.path.join(root, "config", "letibot")
    os.makedirs(conf, exist_ok=True)
    url = proxy.rstrip("/") + "/v1/chat/completions"
    with open(os.path.join(conf, "providers.toml"), "w") as f:
        f.write(
            "# rollout door: the recording proxy in front of the trainer's sampler\n"
            "[provider.rollout]\n"
            'protocol = "chat-completions"\n'
            f"url = {json.dumps(url)}\n"
            f"model = {json.dumps(model)}\n"
            'hosting = "self"\n'
            f"window = {int(window)}\n\n"
            "[default]\n"
            'provider = "rollout"\n'
            f"model = {json.dumps(model)}\n"
        )
    # A host rollout has no VM boundary to grant allow-all inside, so its commands are preapproved.
    with open(os.path.join(conf, "permission.json"), "w") as f:
        f.write('{"bash": {"*": "allow"}, "edit": "allow", "write": "allow"}\n')
    return os.path.join(root, "config")


def harnessd_argv(a, root, ws, session):
    # A host session's shell needs a cgroup subtree of its own; a VM session's tools run in the guest.
    scope = ["systemd-run", "--user", "--scope", "-p", "Delegate=yes", "--quiet", "--"] if a.where == "host" else []
    argv = [
        *scope,
        a.harnessd,
        "--socket", os.path.join(root, "daemon.sock"),
        "--store", os.path.join(root, "sessions.db"),
        "--workspace", ws,
        "--session", session,
        "--title", f"rollout {a.task_id}",
        "--role", "leticode",
        "--bash",
        "--provider", "rollout",
        "--one-shot-budget", a.budget,
        "--max-tool-rounds", str(a.max_rounds),
        "--summary-json", os.path.join(root, "summary.json"),
    ]
    if a.where == "firecode":
        argv += ["--where", "firecode", "--mode", "allow-all"]
        for v in a.vm_arg:
            argv += ["--vm-arg", v]
    argv += ["--prompt", a.instruction]
    return argv


def metrics_counts(root, session):
    """tool errors and edits from the run's own metrics.db (beside its store); the summary has no error count."""
    path = os.path.join(root, "metrics.db")
    out = {"tool_errors": None, "edits": None, "turn_outcomes": []}
    if not os.path.exists(path):
        return out
    db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        rows = db.execute(
            "SELECT outcome, json_extract(attrs,'$.tool_errors') FROM event WHERE kind='turn.end' AND session_id=?",
            (session,),
        ).fetchall()
        out["turn_outcomes"] = [r[0] for r in rows]
        out["tool_errors"] = sum(int(r[1] or 0) for r in rows)
        out["edits"] = db.execute(
            "SELECT count(*) FROM event WHERE kind='tool.call' AND session_id=? AND outcome='ok'"
            " AND json_extract(attrs,'$.edit')=1",
            (session,),
        ).fetchone()[0]
    except sqlite3.Error:
        pass
    finally:
        db.close()
    return out


def verify_host(a, task, ws, start, root):
    p = subprocess.run(
        [sys.executable, "-I", a.verify, task["dir"], ws, start, "--log", os.path.join(root, "verify.log")],
        capture_output=True, text=True, timeout=a.verify_timeout, check=False,
    )
    return read_verdict(p)


def verify_firecode(a, task, ws, start, root):
    """The verifier in a VM of its own over the finished tree: the model's code never runs on the host."""
    vdir = os.path.join(ws, ".rollout-verify")
    shutil.copytree(os.path.dirname(os.path.abspath(a.verify)), os.path.join(vdir, "bin"))
    shutil.copytree(task["dir"], os.path.join(vdir, "task"))
    cmd = f"python3 -I .rollout-verify/bin/{os.path.basename(a.verify)} .rollout-verify/task . {shlex.quote(start)}"
    fc = [a.firecode]
    up = sh(*fc, "up", "--project", ws, *a.vm_arg, check=False)
    if up.returncode != 0:
        return None, f"firecode up: exit {up.returncode}"
    try:
        p = subprocess.run([*fc, "in", "--project", ws, cmd], capture_output=True, text=True, timeout=a.verify_timeout, check=False)
    finally:
        sh(*fc, "down", "--discard", "--project", ws, check=False)
    return read_verdict(p)


def read_verdict(proc):
    """verify.py prints its verdict as the last line of stdout: score 1 or 0, an outcome and a reason."""
    lines = [line for line in proc.stdout.splitlines() if line.startswith("{")]
    try:
        v = json.loads(lines[-1])
    except (IndexError, ValueError):
        return None, f"no verdict (exit {proc.returncode})"
    return v.get("score") == 1, " ".join(x for x in (v.get("outcome"), v.get("reason")) if x)


def run(a):
    if not os.path.isfile(a.verify):
        raise SystemExit(f"--verify {a.verify}: no such file")
    task = tasklib.load_task(os.path.dirname(os.path.abspath(a.task)), os.path.basename(os.path.abspath(a.task)))
    a.task_id = task["id"]
    a.instruction = task["instruction"]
    rid = a.id or uuid.uuid4().hex[:12]
    session = f"r-{rid}"
    root = os.path.join(a.work, rid)
    ws = os.path.join(root, "ws")
    started = time.monotonic()
    out = {"rollout_id": rid, "session": session, "task_id": task["id"], "seed": a.seed, "where": a.where}
    try:
        start = prepare_workspace(task, a.repo, ws)
    except subprocess.CalledProcessError as e:
        out.update(error=f"workspace: {e.stderr.strip()[:200]}", unscorable="workspace")
        return out
    config_home = write_config(root, a.proxy, a.model, a.window)
    data_home = os.path.join(root, "data")
    env = dict(os.environ)
    env.update(XDG_CONFIG_HOME=config_home, XDG_DATA_HOME=data_home, LETIBOT_ROLLOUT_SEED=str(a.seed))
    for k in ("LETIBOT_PERMISSION", "LETIBOT_MODE", "LETIBOT_MODEL", "LETIBOT_VOCAB", "LETIBOT_ENDPOINT"):
        env.pop(k, None)
    with open(os.path.join(root, "harnessd.log"), "w") as log:
        try:
            p = subprocess.run(harnessd_argv(a, root, ws, session), cwd=ws, env=env, stdin=subprocess.DEVNULL,
                               stdout=log, stderr=subprocess.STDOUT, timeout=a.hard_timeout, check=False)
            status = p.returncode
        except subprocess.TimeoutExpired:
            status = None
    try:
        with open(os.path.join(root, "summary.json")) as f:
            summary = json.load(f)
    except (FileNotFoundError, ValueError):
        summary = None
    records = capture.load_records(capture.records_path(a.records, session))
    counts = metrics_counts(root, session)
    passed, why = (None, "the session did not end") if status is None else (
        verify_firecode(a, task, ws, start, root) if a.verify_in == "firecode" else verify_host(a, task, ws, start, root)
    )
    generated = sum(len(r.get("completion_token_ids") or []) for r in records)
    tool_calls = (summary or {}).get("tool_calls", sum(len(r.get("tool_calls") or []) for r in records))
    reason = capture.unscorable(summary, records, passed)
    out.update(
        status=status,
        passed=bool(passed),
        verify=why,
        reward=None if reason else capture.reward(passed, tool_calls, generated, a.w_eff, a.tool_budget),
        tool_calls=tool_calls,
        tool_errors=counts["tool_errors"],
        edits=counts["edits"],
        rounds=(summary or {}).get("rounds"),
        model_calls=len(records),
        output_tokens=generated or (summary or {}).get("output_tokens", 0),
        captured_ok=all(r.get("capture_ok") for r in records if r.get("status", 200) == 200),
        jobs_open=(summary or {}).get("jobs_open"),
        wall_ms=int((time.monotonic() - started) * 1000),
        records=capture.records_path(a.records, session),
        workspace=ws,
    )
    if reason:
        out.update(unscorable=reason, error=reason)
    return out


def parser():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--task", required=True, help="a task folder: tasks/<id>")
    ap.add_argument("--repo", required=True, help="a letibot clone holding every task's base commit")
    ap.add_argument("--work", required=True, help="rollouts go in <work>/<id>/")
    ap.add_argument("--proxy", required=True, help="the recording proxy's base URL")
    ap.add_argument("--records", required=True, help="the proxy's --records directory")
    ap.add_argument("--id")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--model", default="qwen4-rollout")
    ap.add_argument("--where", choices=("host", "firecode"), default="firecode")
    ap.add_argument("--verify-in", choices=("host", "firecode"), default="firecode")
    ap.add_argument("--vm-arg", action="append", default=[])
    ap.add_argument("--harnessd", default=shutil.which("harnessd") or "harnessd")
    ap.add_argument("--firecode", default=shutil.which("firecode") or os.path.expanduser("~/Projects/firecode/bin/firecode"))
    ap.add_argument("--verify", default=DEFAULT_VERIFY)
    ap.add_argument("--budget", default="30m")
    ap.add_argument("--hard-timeout", type=int, default=2400, help="seconds before the session is killed")
    ap.add_argument("--verify-timeout", type=int, default=1800)
    ap.add_argument("--max-rounds", type=int, default=50)
    ap.add_argument("--window", type=int, default=32768)
    ap.add_argument("--w-eff", type=float, default=capture.W_TOOL_EFFICIENCY)
    ap.add_argument("--tool-budget", type=float, default=capture.TOOL_BUDGET)
    return ap


def main(argv=None):
    out = run(parser().parse_args(argv))
    print(json.dumps(out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
