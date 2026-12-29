#!/usr/bin/env python3
"""Sample the next turn at each real refusal and judge it.

    drive_real.py --cases DIR/real.jsonl --out results.jsonl [--provider qwen4] [--samples 3] [--arm base]
                  [--arm 'adapter={"lora":[{"id":0,"scale":1.0}]}'] [--kind SUBSTR] [--hard-only] [--concurrency 1]

The prefixes are 100k tokens and more, so the samples of one stand together and share its prefill.
"""
import argparse
import concurrent.futures
import json
import os
import sys
import time
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import drive  # noqa: E402
import real  # noqa: E402


def sample(door, c, arm, n, cap):
    started = time.monotonic()
    head = {"model": door.model, "tools": c["tools"], "priority": "background", "max_tokens": cap}
    r = door.chat(drive.request(head, c, arm, c["messages"], zlib.crc32(f"{c['id']}/{n}".encode()), cap))
    choice = r["choices"][0]
    msg = {k: v for k, v in choice["message"].items() if k in ("role", "content", "reasoning_content", "tool_calls") and v is not None}
    calls = [(x["function"]["name"], json.loads(real.valid(x["function"]["arguments"]))) for x in msg.get("tool_calls") or []]
    outcome, detail = ("hit the token cap", None) if choice.get("finish_reason") == "length" else real.judge(c, calls)
    return {"kind": "real", "arm": arm["name"], "id": c["id"], "sample": n, "fault": c["kind"], "hard": c["hard"], "from": c["model"],
            "real_outcome": c["real_outcome"], "outcome": outcome, "reason": detail, "prompt_tokens": r["usage"]["prompt_tokens"],
            "completion_tokens": r["usage"]["completion_tokens"], "seconds": round(time.monotonic() - started, 1), "transcript": [msg]}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--cases", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--provider", default="qwen4")
    p.add_argument("--arm", action="append")
    p.add_argument("--samples", type=int, default=3)
    p.add_argument("--kind", default="")
    p.add_argument("--hard-only", action="store_true")
    p.add_argument("--concurrency", type=int, default=1)
    p.add_argument("--max-tokens", type=int, default=8192)
    p.add_argument("--timeout", type=int, default=1800)
    a = p.parse_args()
    if not 1 <= a.concurrency <= drive.MAX_CONCURRENCY:
        p.error(f"--concurrency is 1 to {drive.MAX_CONCURRENCY}: the servers also carry production")
    with open(a.cases) as f:
        cases = [c for c in map(json.loads, f) if a.kind in c["kind"] and (c["hard"] or not a.hard_only)]
    arms = []
    for spec in a.arm or ["base"]:
        name, _, body = spec.partition("=")
        arms.append({"name": name, "body": json.loads(body) if body else {}})
    door = drive.Door(a.provider, a.timeout)
    if any(x["body"] for x in arms):
        small = min(cases, key=lambda c: len(json.dumps(c["messages"])))
        drive.check_switch(door, {"model": door.model, "tools": small["tools"], "priority": "background"}, small, arms)
    done = set()
    if os.path.exists(a.out):
        with open(a.out) as f:
            done = {(r["arm"], r["id"], r["sample"]) for r in map(json.loads, f) if "outcome" in r}
    todo = [(arm, c, n) for c in cases for arm in arms for n in range(a.samples) if (arm["name"], c["id"], n) not in done]
    bad = 0
    with open(a.out, "a") as out, concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool:
        jobs = {pool.submit(sample, door, c, arm, n, a.max_tokens): (arm, c, n) for arm, c, n in todo}
        for i, j in enumerate(concurrent.futures.as_completed(jobs), 1):
            arm, c, n = jobs[j]
            try:
                r = j.result()
                line = f"{r['outcome']} {r['reason'] or ''} ({r['prompt_tokens']} tokens, {r['seconds']} s)"
            except Exception as e:  # a lost sample is a row of its own and is taken again on a re-run
                bad += 1
                r = {"kind": "real", "arm": arm["name"], "id": c["id"], "sample": n, "error": f"{type(e).__name__}: {e}"}
                line = r["error"]
            out.write(json.dumps(r, ensure_ascii=False) + "\n")
            out.flush()
            print(f"[{i}/{len(jobs)}] {arm['name']} {c['kind']} {'hard' if c['hard'] else 'control'} {c['id']} #{n}: {line}", file=sys.stderr)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
