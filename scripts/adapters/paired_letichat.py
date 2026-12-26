#!/usr/bin/env python3
"""Paired eval of a letichat LoRA checkpoint against base on one vLLM: the held-out letichat split plus
the family-record items (B, B2) of measured-all.jsonl, n samples per task and arm, same seeds, the
training request (thinking off, temperature 0.8, full vocabulary).

    paired_letichat.py --url URL --adapter NAME --out DIR [--n 8] [--concurrency 96]
"""
import argparse
import collections
import concurrent.futures
import json
import math
import os
import sys
import threading
import time
import urllib.request

ADAPTERS = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, ADAPTERS)
import chat_rollout  # noqa: E402
import letichat  # noqa: E402
import letichat_ground  # noqa: E402

MEASURED = "/home/dead/letibot-build/qwen4-data-loop/measured-all.jsonl"
KEEP = "/home/dead/letibot-build/qwen4-data-loop/keep-1226.json"
FULL_VOCAB = {"top_p": 1.0, "top_k": -1, "min_p": 0.0, "repetition_penalty": 1.0,
              "presence_penalty": 0.0, "frequency_penalty": 0.0}


def eval_tasks():
    held = letichat.split(letichat.all_tasks())[1]
    keep = set(json.load(open(KEEP))["kept_ids"])
    for t in held:
        t["set"] = "heldout"
        t["group"] = t.get("cat") or f"{t.get('tier', 'base')}/{t['kind']}"
        t["kept"] = t["id"] in keep
    snap = letichat.snapshot()
    fam = []
    with open(MEASURED) as f:
        for line in f:
            it = json.loads(line)
            if it["cat"] in ("B", "B2"):
                t = letichat_ground.make_task(snap, it)
                t.update(set="family", group=it["cat"], kept=False, base_prod=f"{it['solved']}/{it['of']}")
                fam.append(t)
    return held + fam


def sample(url, model, task, k, timeout=300):
    body = {"model": model, "messages": task["messages"], "max_tokens": chat_rollout.MAX_TOKENS.get(task["kind"], 300),
            "temperature": 0.8, "seed": k, "chat_template_kwargs": {"enable_thinking": False}, **FULL_VOCAB}
    if task.get("tools"):
        body["tools"] = task["tools"]
    req = urllib.request.Request(url.rstrip("/") + "/v1/chat/completions", json.dumps(body).encode(),
                                 {"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            resp = json.loads(r.read())
    except (OSError, ValueError) as e:
        return {"error": str(e)[:200]}
    msg = (resp.get("choices") or [{}])[0].get("message") or {}
    v = letichat.verify(task, msg)
    return {"passed": bool(v["pass"]), "why": v["why"], "tool": v.get("tool"),
            "out_tokens": (resp.get("usage") or {}).get("completion_tokens")}


def sign_p(wins, losses):
    n = wins + losses
    if n == 0:
        return 1.0
    k = min(wins, losses)
    return min(1.0, 2 * sum(math.comb(n, i) for i in range(k + 1)) / 2 ** n)


def report(tasks, rows, n):
    by_task = collections.defaultdict(lambda: {"base": [], "adapter": []})
    for r in rows:
        if "error" not in r:
            by_task[r["task_id"]][r["arm"]].append(r)
    tmeta = {t["id"]: t for t in tasks}
    groups = collections.defaultdict(lambda: {"tasks": 0, "base": 0, "adapter": 0, "nb": 0, "na": 0, "better": 0,
                                              "worse": 0, "tok_b": [], "tok_a": []})
    regress = []
    for tid, arms in by_task.items():
        t = tmeta[tid]
        b, a = arms["base"], arms["adapter"]
        if not b or not a:
            continue
        pb, pa = sum(x["passed"] for x in b), sum(x["passed"] for x in a)
        rb, ra = pb / len(b), pa / len(a)
        for key in (f"{t['set']}/{t['group']}", f"{t['set']}/ALL", f"{t['set']}/kept={t['kept']}"):
            g = groups[key]
            g["tasks"] += 1
            g["base"] += pb
            g["adapter"] += pa
            g["nb"] += len(b)
            g["na"] += len(a)
            g["better"] += ra > rb
            g["worse"] += ra < rb
            g["tok_b"] += [x["out_tokens"] or 0 for x in b]
            g["tok_a"] += [x["out_tokens"] or 0 for x in a]
        if ra < rb:
            fails = collections.Counter(x["why"] for x in a if not x["passed"])
            regress.append({"task_id": tid, "set": t["set"], "group": t["group"], "lang": t["lang"],
                            "base": f"{pb}/{len(b)}", "adapter": f"{pa}/{len(a)}", "delta": round(ra - rb, 3),
                            "adapter_fail_why": fails.most_common(2),
                            "text": t["messages"][-1]["content"][-140:]})
    out = {}
    for key, g in sorted(groups.items()):
        out[key] = {"tasks": g["tasks"], "base": round(g["base"] / g["nb"], 3), "adapter": round(g["adapter"] / g["na"], 3),
                    "delta": round(g["adapter"] / g["na"] - g["base"] / g["nb"], 3),
                    "tasks_better": g["better"], "tasks_worse": g["worse"], "sign_p": round(sign_p(g["better"], g["worse"]), 4),
                    "out_tokens_base": round(sum(g["tok_b"]) / max(1, len(g["tok_b"])), 1),
                    "out_tokens_adapter": round(sum(g["tok_a"]) / max(1, len(g["tok_a"])), 1)}
    regress.sort(key=lambda r: r["delta"])
    return {"n": n, "groups": out, "regressions": regress,
            "errors": sum("error" in r for r in rows)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--base", default="qwen4-rollout")
    ap.add_argument("--adapter", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--n", type=int, default=8)
    ap.add_argument("--concurrency", type=int, default=96)
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    tasks = eval_tasks()
    path = os.path.join(a.out, "results.jsonl")
    done = set()
    rows = []
    if os.path.exists(path):
        for line in open(path):
            r = json.loads(line)
            rows.append(r)
            if "error" not in r:
                done.add((r["task_id"], r["arm"], r["k"]))
    jobs = [(t, arm, model, k) for t in tasks for k in range(a.n)
            for arm, model in (("base", a.base), ("adapter", a.adapter)) if (t["id"], arm, k) not in done]
    print(f"{len(tasks)} tasks, {len(jobs)} samples to run", file=sys.stderr, flush=True)
    lock = threading.Lock()
    t0 = time.monotonic()

    def one(job):
        t, arm, model, k = job
        r = {"task_id": t["id"], "arm": arm, "k": k, "set": t["set"], "group": t["group"], **sample(a.url, model, t, k)}
        with lock:
            rows.append(r)
            with open(path, "a") as f:
                f.write(json.dumps(r, ensure_ascii=False) + "\n")

    with concurrent.futures.ThreadPoolExecutor(a.concurrency) as ex:
        list(ex.map(one, jobs))
    rep = report(tasks, [r for r in rows if "error" not in r] + [r for r in rows if "error" in r], a.n)
    rep["wall_s"] = round(time.monotonic() - t0, 1)
    with open(os.path.join(a.out, "report.json"), "w") as f:
        json.dump(rep, f, indent=1, ensure_ascii=False)
    for key, g in rep["groups"].items():
        print(key, g)
    print("regressions", len(rep["regressions"]), "errors", rep["errors"])


if __name__ == "__main__":
    main()
