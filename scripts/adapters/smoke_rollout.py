#!/usr/bin/env python3
"""End-to-end check of the rollout path: sampler -> proxy -> letibot one-shot -> verifier -> turns.

    smoke_rollout.py --tasks-dir DIR --task ID --repo REPO --work DIR [--harnessd PATH]
                     [--upstream URL] [--where host|firecode] [--verify-in host|firecode]

With no --upstream a scripted fake sampler answers: the `oracle` rollout applies the task's
reference patch and must score 1, the `idle` rollout does nothing and must score 0. With
--upstream (the window's vLLM) one real rollout runs. Exit 0 when every check holds.
"""
import argparse
import json
import os
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "..", "tests", "adapters"))
import capture
import proxy
import rollout as rolloutlib
import tasks as tasklib


def oracle_script(patch):
    # Keyed on the conversation, not the call count: a side call (a compaction, a title) is no turn.
    def script(n, body):
        if not any(m.get("role") == "tool" for m in body.get("messages") or []) and body.get("tools"):
            return {"tool_call": {"name": "bash", "arguments": {"command": f"git apply {patch} && git status --short"}}}
        return {"content": "Applied the change."}

    return script


def idle_script(n, body):
    return {"content": "Nothing to do."}


def one(args, task, records, proxy_url, rid):
    a = rolloutlib.parser().parse_args([
        "--task", task["dir"], "--repo", args.repo, "--work", args.work, "--proxy", proxy_url,
        "--records", records, "--id", rid, "--where", args.where, "--verify-in", args.verify_in,
        "--budget", args.budget, "--max-rounds", "8", "--window", str(args.window), "--verify", args.verify,
    ])
    if args.harnessd:
        a.harnessd = args.harnessd
    return rolloutlib.run(a)


def check(out, records_ok, want_pass):
    problems = []
    if out.get("unscorable"):
        problems.append(f"unscorable: {out['unscorable']}")
    if want_pass is not None and out.get("passed") != want_pass:
        problems.append(f"passed={out.get('passed')} want {want_pass} ({out.get('verify')})")
    if not records_ok:
        problems.append("records do not make training turns")
    return problems


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--tasks-dir", required=True)
    ap.add_argument("--task", required=True)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--harnessd")
    ap.add_argument("--upstream")
    ap.add_argument("--kind", default="vllm", choices=("vllm", "llamacpp"))
    ap.add_argument("--model", default="qwen4-rollout")
    ap.add_argument("--where", default="host", choices=("host", "firecode"))
    ap.add_argument("--verify-in", default="host", choices=("host", "firecode"))
    ap.add_argument("--budget", default="20m")
    ap.add_argument("--window", type=int, default=131072)
    ap.add_argument("--verify", default=rolloutlib.DEFAULT_VERIFY, help="adapters-tasks/bin/verify.py")
    a = ap.parse_args(argv)
    a.tasks_dir = os.path.abspath(a.tasks_dir)
    task = tasklib.load_task(a.tasks_dir, a.task)
    records = tempfile.mkdtemp(prefix="smoke-records-", dir=a.work if os.path.isdir(a.work) else None)
    runs = []
    if a.upstream:
        runs.append(("real", None, a.upstream))
    else:
        from fake_vllm import FakeVllm

        runs.append(("oracle", True, FakeVllm(oracle_script(os.path.join(task["dir"], "reference.patch")))))
        runs.append(("idle", False, FakeVllm(idle_script)))
    failed = 0
    for name, want, up in runs:
        url = up if isinstance(up, str) else up.url
        sampling = {"temperature": 0.8, "top_p": 1.0, "top_k": -1}
        cfg = proxy.Config(url, records, a.kind, sampling, {"enable_thinking": False}, model=a.model)
        server = proxy.serve("127.0.0.1:0", cfg)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            out = one(a, task, records, f"http://127.0.0.1:{server.server_address[1]}", f"smoke-{name}-{os.getpid()}")
        finally:
            server.shutdown()
            if not isinstance(up, str):
                up.close()
        try:
            ts = capture.turns(capture.load_records(out["records"])) if out.get("records") else []
            ok = bool(ts)
        except capture.CaptureError:
            ts, ok = [], False
        out["turns"] = len(ts)
        out["rows"] = capture.segments(ts)
        problems = check(out, ok, want)
        failed += bool(problems)
        print(json.dumps({"run": name, "problems": problems, **out}))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
