#!/usr/bin/env python3
"""Pass rate of a served model on the held-out tool-use rows.

    eval_tooluse.py --data HELDOUT.jsonl --schemas SCHEMAS.json --out DIR
                    [--url URL] [--model NAME] [--concurrency 2] [--until 06:00]
                    [--lora-scale S] [--self-check] [--rescore]

URL and model default to letibot's `provider.qwen4` entry (providers.toml); only `url` and `model`
are read from it. Every request is batch work: `"priority": "background"` in the body and
`X-Llama-Priority: batch`, `cache_prompt: false`, greedy, thinking off. `--until` is the local
wall time to stop dispatching. DIR/samples.jsonl gets one line per row as it lands and a rerun skips
rows already there; DIR/summary.json is rewritten at the end. `--lora-scale` adds a per-request
`lora` list (llama-server adapter 0) for the base-vs-adapter run after the window. `--self-check`
grades each row's own reference instead of calling a model: every row must pass. `--rescore`
grades the stored replies again after a scoring change.
"""
import argparse
import collections
import concurrent.futures
import datetime as dt
import json
import os
import sys
import threading
import time
import tomllib
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tooluse_format as tf  # noqa: E402

PROVIDERS = os.path.expanduser("~/.config/letibot/providers.toml")


def provider_endpoint(name="qwen4"):
    """`url` and `model` of a provider entry; nothing else of the file is kept."""
    with open(PROVIDERS, "rb") as f:
        p = tomllib.load(f).get("provider", {}).get(name, {})
    return p.get("url"), p.get("model")


def full_target(row):
    s = json.dumps(row["corrected_action"], ensure_ascii=False)
    return tf.CUT not in s and tf.ELIDED not in s


def request(a, row, schemas):
    body = {"model": a.model, "messages": tf.messages(row), "tools": tf.tools_for(row, schemas),
            "max_tokens": a.max_tokens, "temperature": 0.0, "top_p": 1.0, "seed": 0,
            "chat_template_kwargs": {"enable_thinking": a.thinking},
            "priority": "background", "cache_prompt": False}
    if a.lora_scale is not None:
        body["lora"] = [{"id": 0, "scale": a.lora_scale}]
    headers = {"Content-Type": "application/json", "X-Llama-Priority": "batch"}
    req = urllib.request.Request(a.url, json.dumps(body).encode(), headers)
    t0 = time.monotonic()
    with urllib.request.urlopen(req, timeout=a.timeout) as r:
        resp = json.loads(r.read())
    choice = (resp.get("choices") or [{}])[0]
    return choice.get("message") or {}, choice.get("finish_reason"), resp.get("usage") or {}, time.monotonic() - t0


def one(a, row, schemas):
    if a.self_check:
        msg = tf.target(row)
        fin, usage, secs = "self", {}, 0.0
    else:
        try:
            msg, fin, usage, secs = request(a, row, schemas)
        except (OSError, ValueError) as e:
            return {"id": row["id"], "error": str(e)[:200]}
    s = tf.score(row, msg, schemas)
    s.update({"full_target": full_target(row), "finish": fin, "secs": round(secs, 2),
              "prompt_tokens": usage.get("prompt_tokens"), "completion_tokens": usage.get("completion_tokens"),
              "reply": {"content": (msg.get("content") or "")[:400],
                        "tool_calls": [c.get("function") for c in msg.get("tool_calls") or []][:3]}})
    return s


def rate(rs):
    n = len(rs)
    p = sum(r["pass"] for r in rs)
    pl = sum(r.get("pass_lenient", r["pass"]) for r in rs)
    return {"n": n, "pass": p, "pass_rate": round(p / n, 4) if n else None,
            "pass_lenient": pl, "pass_lenient_rate": round(pl / n, 4) if n else None}


def summarize(results, label):
    ok = [r for r in results if "error" not in r]
    calls = [r for r in ok if not r["refusal_row"]]
    out = {"label": label, "rows": len(results), "errors": len(results) - len(ok), **rate(ok),
           "full_target": rate([r for r in ok if r["full_target"]]),
           "cut_or_elided_target": rate([r for r in ok if not r["full_target"]]),
           "call_rows": {**rate(calls),
                         "name_ok": sum(r["name_ok"] for r in calls), "args_ok": sum(r["args_ok"] for r in calls),
                         "schema_ok": sum(r["schema_ok"] for r in calls), "parse_ok": sum(r["parse_ok"] for r in calls),
                         "no_call": sum(r["n_calls"] == 0 for r in calls),
                         "repeated_refused_call": sum(r["repeat"] for r in calls),
                         "hit_max_tokens": sum(r.get("finish") == "length" for r in calls)},
           "refusal_rows": rate([r for r in ok if r["refusal_row"]])}
    for key in ("tool", "kind", "family"):
        g = collections.defaultdict(list)
        for r in ok:
            g[r[key]].append(r)
        out["by_" + key] = {k: rate(v) for k, v in sorted(g.items())}
    out["why"] = dict(collections.Counter(r["why"].split(" (")[0] if not r["why"].startswith("called")
                                          else "called another tool" for r in ok if not r["pass"]).most_common())
    return out


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--schemas", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--url")
    ap.add_argument("--model")
    ap.add_argument("--provider", default="qwen4")
    ap.add_argument("--concurrency", type=int, default=2)
    ap.add_argument("--until", help="HH:MM local, stop dispatching then")
    ap.add_argument("--max-tokens", type=int, default=2048)
    ap.add_argument("--timeout", type=float, default=300)
    ap.add_argument("--thinking", action="store_true")
    ap.add_argument("--lora-scale", type=float)
    ap.add_argument("--label", default="base")
    ap.add_argument("--self-check", action="store_true")
    ap.add_argument("--rescore", action="store_true", help="grade DIR/samples.jsonl again, no requests")
    a = ap.parse_args(argv)
    if not a.self_check and (not a.url or not a.model):
        url, model = provider_endpoint(a.provider)
        a.url, a.model = a.url or url, a.model or model
    rows = [json.loads(x) for x in open(a.data, encoding="utf-8")]
    schemas = json.load(open(a.schemas))["tools"]
    os.makedirs(a.out, exist_ok=True)
    samples = os.path.join(a.out, "samples.jsonl")
    done = {}
    if os.path.exists(samples) and not a.self_check:
        for x in open(samples):
            r = json.loads(x)
            if "error" not in r:
                done[r["id"]] = r
    if a.rescore:
        by_id = {r["id"]: r for r in rows}
        for i, old in list(done.items()):
            rep = old["reply"]
            msg = {"content": rep["content"], "tool_calls": [{"function": f} for f in rep["tool_calls"]]}
            new = tf.score(by_id[i], msg, schemas)
            done[i] = {**old, **new}
        with open(samples, "w") as fh:
            for r in done.values():
                fh.write(json.dumps(r, ensure_ascii=False) + "\n")
    todo = [] if a.rescore else [r for r in rows if r["id"] not in done]
    stop_at = None
    if a.until:
        h, m = map(int, a.until.split(":"))
        now = dt.datetime.now()
        stop_at = now.replace(hour=h, minute=m, second=0, microsecond=0)
        if stop_at <= now:
            stop_at += dt.timedelta(days=1)
    print(f"{len(rows)} rows, {len(done)} done, {len(todo)} to run against "
          f"{'self-check' if a.self_check else a.url} model {a.model}, concurrency {a.concurrency}"
          + (f", until {stop_at:%F %H:%M}" if stop_at else ""), file=sys.stderr, flush=True)
    lock = threading.Lock()
    results = list(done.values())
    def landed(fut):
        res = fut.result()
        with lock:
            results.append(res)
            if not a.self_check:
                with open(samples, "a") as fh:
                    fh.write(json.dumps(res, ensure_ascii=False) + "\n")
            if len(results) % 20 == 0:
                print(f"{len(results)}/{len(rows)}", file=sys.stderr, flush=True)
        slots.release()

    # At most `concurrency` in flight, so --until is honoured within one request.
    slots = threading.BoundedSemaphore(max(1, a.concurrency))
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, a.concurrency)) as pool:
        for r in todo:
            slots.acquire()
            if stop_at and dt.datetime.now() >= stop_at:
                print("--until reached, not dispatching the rest", file=sys.stderr)
                break
            pool.submit(one, a, r, schemas).add_done_callback(landed)
    summary = summarize(results, a.label)
    summary.update({"url": None if a.self_check else a.url, "model": a.model, "data": os.path.abspath(a.data),
                    "lora_scale": a.lora_scale, "thinking": a.thinking, "finished": dt.datetime.now().isoformat()})
    with open(os.path.join(a.out, "summary.json" if not a.self_check else "self-check.json"), "w") as f:
        json.dump(summary, f, indent=1)
    print(json.dumps({k: summary[k] for k in ("rows", "errors", "pass", "pass_rate", "full_target",
                                              "cut_or_elided_target", "call_rows", "refusal_rows")}, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
