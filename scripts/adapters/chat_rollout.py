#!/usr/bin/env python3
"""One letichat rollout: the task's request through the recording proxy, verified and scored.

    chat_rollout.py --proxy URL --records DIR [--kind KIND] [--limit N] [--model NAME]

The request is the one letichat sends (system prompt, tools, user line); the session id names the
rollout, so the proxy files its token ids under it. Prints one JSON line per rollout and a
per-kind summary. No letibot session, no VM: the verifier is letichat.verify.
"""
import argparse
import json
import os
import sys
import time
import urllib.request
import uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import capture
import letichat

MAX_TOKENS = {"router": 300, "reminder": 300, "title": 24, "kid": 300, "multi": 400, "answer": 200, "ground": 1500}


def request(proxy, session, model, task, timeout=300):
    body = {"model": model, "messages": task["messages"], "max_tokens": MAX_TOKENS.get(task["kind"], 300),
            "chat_template_kwargs": task.get("chat_template_kwargs") or {"enable_thinking": False}}
    if task.get("tools"):
        body["tools"] = task["tools"]
    req = urllib.request.Request(proxy.rstrip("/") + "/v1/chat/completions", json.dumps(body).encode(),
                                 {"Content-Type": "application/json", "X-Session-Id": session})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


def run(task, proxy, records, model="qwen4-rollout", rid=None):
    rid = rid or uuid.uuid4().hex[:12]
    session = f"c-{rid}"
    started = time.monotonic()
    out = {"rollout_id": rid, "session": session, "task_id": task["id"], "kind": task["kind"], "lang": task["lang"]}
    try:
        resp = request(proxy, session, model, task)
    except (OSError, ValueError) as e:
        out.update(error=f"request: {e}", unscorable="the sampler failed")
        return out
    msg = (resp.get("choices") or [{}])[0].get("message") or {}
    verdict = letichat.verify(task, msg)
    recs = capture.load_records(capture.records_path(records, session))
    tokens = sum(len(r.get("completion_token_ids") or []) for r in recs) or (resp.get("usage") or {}).get(
        "completion_tokens", 0)
    out.update(passed=verdict["pass"], checks=verdict["checks"], why=verdict["why"],
               reward=letichat.reward(task, verdict, tokens), output_tokens=tokens,
               tool_calls=len(msg.get("tool_calls") or []), model_calls=len(recs),
               captured_ok=bool(recs) and all(r.get("capture_ok") for r in recs),
               ms=int((time.monotonic() - started) * 1000), records=capture.records_path(records, session))
    if not recs:
        out.update(unscorable="no record", error="no record")
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--proxy", required=True)
    ap.add_argument("--records", required=True)
    ap.add_argument("--model", default="qwen4-rollout")
    ap.add_argument("--kind", action="append")
    ap.add_argument("--limit", type=int)
    ap.add_argument("--split", choices=("train", "heldout", "all"), default="all")
    a = ap.parse_args(argv)
    tasks = letichat.all_tasks()
    if a.split != "all":
        tasks = letichat.split(tasks)[0 if a.split == "train" else 1]
    if a.kind:
        tasks = [t for t in tasks if t["kind"] in a.kind]
    tasks = tasks[: a.limit] if a.limit else tasks
    by = {}
    for t in tasks:
        o = run(t, a.proxy, a.records, a.model)
        print(json.dumps(o, ensure_ascii=False), flush=True)
        s = by.setdefault(t["kind"], [0, 0, 0])
        s[0] += 1
        s[1] += bool(o.get("passed"))
        s[2] += o.get("output_tokens") or 0
    print(json.dumps({"summary": {k: {"n": n, "pass": p, "out_tokens_mean": round(tok / n, 1)}
                                  for k, (n, p, tok) in by.items()}}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
