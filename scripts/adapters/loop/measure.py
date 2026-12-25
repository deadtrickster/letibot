#!/usr/bin/env python3
"""Solve rate of candidate grounding items on base qwen4, n samples each, under solve_rate.py's terms.

    measure.py --items FILE --out DIR --url URL --until HH:MM [--n 8] [--concurrency 2]

Same request and verifier as the trainer's rollout (letichat.verify via solve_rate.sample). Samples
append to DIR/samples.jsonl as they land; a rerun skips what is done. Items run one after another,
so a run cut at the deadline leaves whole items. Two stages save the window: `--n 4` on everything,
then `--n 8 --mixed-at 4` tops up only the items 4 samples left mixed.
"""
import argparse
import concurrent.futures
import datetime as dt
import json
import os
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import letichat  # noqa: E402
import letichat_ground  # noqa: E402
import solve_rate  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--items", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--url", required=True)
    ap.add_argument("--until", required=True)
    ap.add_argument("--n", type=int, default=8)
    ap.add_argument("--concurrency", type=int, default=2)
    ap.add_argument("--model", default="qwen4-35b-a3b")
    ap.add_argument("--temperature", type=float, default=0.8)
    ap.add_argument("--timeout", type=int, default=180)
    ap.add_argument("--mixed-at", type=int, help="only items already sampled this often with mixed results")
    a = ap.parse_args()
    a.header = ["X-Llama-Priority: batch"]
    a.no_cache_prompt = True
    os.makedirs(a.out, exist_ok=True)
    snap = letichat.snapshot()
    with open(a.items) as f:
        items = [json.loads(line) for line in f if line.strip()]
    tasks = [letichat_ground.make_task(snap, it) for it in items]
    samples = os.path.join(a.out, "samples.jsonl")
    done = solve_rate.load_done(samples)
    hh, mm = map(int, a.until.split(":"))
    now = dt.datetime.now()
    deadline = now.replace(hour=hh, minute=mm, second=0, microsecond=0)
    if deadline <= now:
        deadline += dt.timedelta(days=1)
    if a.mixed_at:
        def mixed(t):
            got = [v for k, v in done.get(t["id"], {}).items() if k < a.mixed_at]
            return len(got) == a.mixed_at and 0 < sum(got) < a.mixed_at
        tasks = [t for t in tasks if mixed(t)]
    jobs = [(t, k) for t in tasks for k in range(a.n) if k not in done.get(t["id"], {})]
    lock = threading.Lock()

    def write(r):
        with lock, open(samples, "a") as f:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
            if "error" not in r:
                done.setdefault(r["task_id"], {})[r["k"]] = r["passed"]

    stopped = False
    with concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool:
        pending, it = set(), iter(jobs)
        while True:
            while len(pending) < a.concurrency:
                if dt.datetime.now() >= deadline:
                    stopped = True
                    break
                job = next(it, None)
                if job is None:
                    break
                pending.add(pool.submit(solve_rate.sample, a, *job))
            if not pending:
                break
            fin, pending = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
            for f in fin:
                write(f.result())
    s = solve_rate.summarize(tasks, done, a.n)
    with open(os.path.join(a.out, "summary.json"), "w") as f:
        json.dump(s, f, indent=1)
    print(json.dumps({k: s[k] for k in ("complete_tasks", "kept")} | {"stopped": stopped}))


if __name__ == "__main__":
    main()
