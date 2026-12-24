#!/usr/bin/env python3
"""The solve-rate filter: sample every letichat task N times from the base model, keep the mixed ones.

    solve_rate.py --url http://HOST:PORT --out DIR [--n 8] [--concurrency 2] [--until 06:00]
                  [--model NAME] [--header K:V]... [--no-cache-prompt] [--temperature 0.8]

A task the base always solves, or never solves, gives GRPO a group with one reward and teaches
nothing; one solved 1 to n-1 times out of n is kept. Every sample is appended to DIR/samples.jsonl as
it lands, so a run cut short is usable and a rerun skips what is done. `--until` is the local wall
time to stop dispatching; DIR/summary.json is rewritten after every task.
"""
import argparse
import concurrent.futures
import datetime as dt
import json
import os
import sys
import threading
import time
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import letichat

MAX_TOKENS = {"router": 300, "reminder": 300, "title": 24, "kid": 300, "multi": 400, "answer": 200, "ground": 1500}


def sample(a, task, k):
    body = {"model": a.model, "messages": task["messages"], "max_tokens": MAX_TOKENS.get(task["kind"], 300),
            "temperature": a.temperature, "top_p": 1.0,
            "chat_template_kwargs": task.get("chat_template_kwargs") or {"enable_thinking": False},
            "seed": k}
    if task.get("tools"):
        body["tools"] = task["tools"]
    if a.no_cache_prompt:
        body["cache_prompt"] = False
    headers = {"Content-Type": "application/json", **{k.strip(): v.strip() for k, v in (h.split(":", 1) for h in a.header)}}
    req = urllib.request.Request(a.url.rstrip("/") + "/v1/chat/completions", json.dumps(body).encode(), headers)
    started = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=a.timeout) as r:
            resp = json.loads(r.read())
    except (OSError, ValueError) as e:
        return {"task_id": task["id"], "k": k, "error": str(e)[:200]}
    msg = (resp.get("choices") or [{}])[0].get("message") or {}
    v = letichat.verify(task, msg)
    return {"task_id": task["id"], "k": k, "kind": task["kind"], "tier": task.get("tier", "base"),
            "lang": task["lang"], "passed": v["pass"], "why": v["why"], "tool": v.get("tool"),
            "reasoning_chars": v.get("reasoning_chars"),
            "out_tokens": (resp.get("usage") or {}).get("completion_tokens"),
            "ms": int((time.monotonic() - started) * 1000)}


def load_done(path):
    done = {}
    try:
        with open(path) as f:
            for line in f:
                r = json.loads(line)
                if "error" not in r:
                    done.setdefault(r["task_id"], {})[r["k"]] = r["passed"]
    except FileNotFoundError:
        pass
    return done


def summarize(tasks, done, n):
    per, kept, by = {}, [], {}
    for t in tasks:
        got = done.get(t["id"], {})
        if len(got) < n:
            continue
        s = sum(got.values())
        per[t["id"]] = s
        b = by.setdefault(f"{t.get('tier', 'base')}/{t['kind']}", {"tasks": 0, "kept": 0, "always": 0, "never": 0,
                                                                     "pass_rate": 0.0})
        b["tasks"] += 1
        b["pass_rate"] += s / n
        if 0 < s < n:
            kept.append(t["id"])
            b["kept"] += 1
        elif s == n:
            b["always"] += 1
        else:
            b["never"] += 1
    for b in by.values():
        b["pass_rate"] = round(b["pass_rate"] / b["tasks"], 3)
    return {"n": n, "complete_tasks": len(per), "kept": len(kept), "kept_ids": kept, "solved": per, "by": by}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--url", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--model", default="qwen4-35b-a3b")
    ap.add_argument("--n", type=int, default=8)
    ap.add_argument("--concurrency", type=int, default=2)
    ap.add_argument("--temperature", type=float, default=0.8)
    ap.add_argument("--header", action="append", default=[])
    ap.add_argument("--no-cache-prompt", action="store_true")
    ap.add_argument("--until", help="local HH:MM to stop dispatching (the next one from now)")
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--limit", type=int)
    a = ap.parse_args(argv)
    os.makedirs(a.out, exist_ok=True)
    samples = os.path.join(a.out, "samples.jsonl")
    deadline = None
    if a.until:
        hh, mm = map(int, a.until.split(":"))
        now = dt.datetime.now()
        deadline = now.replace(hour=hh, minute=mm, second=0, microsecond=0)
        if deadline <= now:
            deadline += dt.timedelta(days=1)
    tasks = letichat.all_tasks()[: a.limit] if a.limit else letichat.all_tasks()
    done = load_done(samples)
    jobs = [(t, k) for t in tasks for k in range(a.n) if k not in done.get(t["id"], {})]
    lock = threading.Lock()
    stopped = False

    def write(r):
        with lock, open(samples, "a") as f:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
            if "error" not in r:
                done.setdefault(r["task_id"], {})[r["k"]] = r["passed"]
            s = summarize(tasks, done, a.n)
            with open(os.path.join(a.out, "summary.json.part"), "w") as g:
                json.dump(s, g, indent=1)
            os.replace(os.path.join(a.out, "summary.json.part"), os.path.join(a.out, "summary.json"))

    with concurrent.futures.ThreadPoolExecutor(max_workers=a.concurrency) as pool:
        pending = set()
        it = iter(jobs)
        while True:
            while len(pending) < a.concurrency:
                if deadline and dt.datetime.now() >= deadline:
                    stopped = True
                    break
                job = next(it, None)
                if job is None:
                    break
                pending.add(pool.submit(sample, a, *job))
            if not pending:
                break
            finished, pending = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
            for f in finished:
                write(f.result())
    s = summarize(tasks, done, a.n)
    print(json.dumps({k: s[k] for k in ("n", "complete_tasks", "kept", "by")} | {"stopped_at_deadline": stopped}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
