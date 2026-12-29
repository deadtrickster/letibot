#!/usr/bin/env python3
"""Ask every retrieval item of each arm, play the lookups from canned results, judge.

    drive_retrieval.py --cases DIR --out retrieval.jsonl [--items household.json] [--model qwen4] [--samples 3] [--head lazy|direct]
                       [--no-nudge] [--only SUBSTR] [--concurrency 2]

Each model runs bare and with the nudge, over two heads: `lazy` is the captured head, where the kb is
behind mcp_search and mcp_call as in a session today; `direct` adds kb_search as a tool of its own.
--model takes NAME=PROVIDER[:JSON] as in drive_rooms.py.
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
import retrieval  # noqa: E402

TURNS = 8


def sample(arm, item, n, cap):
    arm["door"].resent()
    judge, new, tokens, how, text, started = retrieval.Judge(item), [], 0, "turns", "", time.monotonic()
    messages = [*arm["system"], {"role": "user", "content": item["text"]}]
    for turn in range(TURNS):
        body = drive.request(arm["head"], {"id": "retrieval"}, arm, messages + new, zlib.crc32(f"{item['id']}/{n}".encode()) + turn, cap)
        r = arm["door"].chat(body)
        choice = r["choices"][0]
        msg = {k: v for k, v in choice["message"].items() if k in ("role", "content", "reasoning_content", "tool_calls") and v is not None}
        msg.setdefault("content", None)
        new.append(msg)
        tokens += r["usage"]["completion_tokens"]
        text = msg["content"] or ""
        calls = []
        for c in msg.get("tool_calls") or []:
            try:
                args = json.loads(c["function"]["arguments"])
            except ValueError:
                args = {}
            tool, args = retrieval.resolve(c["function"]["name"], args, arm["kind"])
            calls.append((tool, args))
            new.append({"role": "tool", "tool_call_id": c["id"], "content": retrieval.play(item, tool, args)})
        judge.turn(turn, tokens, calls, text)
        if choice.get("finish_reason") == "length":
            how = "length"
            break
        if judge.done:
            how = "ended"
            break
    return {"kind": "retrieval", "arm": arm["name"], "id": item["id"], "group": item["group"], "sample": n, "outcome": judge.verdict(text, how), "reason": None,
            **judge.facts(), "turns": sum(m["role"] == "assistant" for m in new), "completion_tokens": tokens,
            "resent": arm["door"].resent(), "seconds": round(time.monotonic() - started, 1), "transcript": [{"role": "user", "content": item["text"]}, *new]}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--cases", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--items")
    p.add_argument("--model", action="append")
    p.add_argument("--head", action="append", choices=retrieval.HEADS)
    p.add_argument("--no-nudge", action="store_true")
    p.add_argument("--samples", type=int, default=3)
    p.add_argument("--only", default="")
    p.add_argument("--concurrency", type=int, default=2)
    p.add_argument("--max-tokens", type=int, default=8192)
    p.add_argument("--timeout", type=int, default=900)
    a = p.parse_args()
    if not 1 <= a.concurrency <= drive.MAX_CONCURRENCY:
        p.error(f"--concurrency is 1 to {drive.MAX_CONCURRENCY}: the servers also carry production")
    with open(os.path.join(a.cases, "head.json")) as f:
        head = json.load(f)
    with open(os.path.join(a.cases, "cases.jsonl")) as f:
        system = [m for m in json.loads(f.readline())["messages"] if m["role"] == "system"]
    items = [i for i in retrieval.items(a.items) if a.only in i["id"]]
    arms = []
    for spec in a.model or ["qwen4"]:
        name, _, rest = spec.partition("=")
        provider, _, body = (rest or name).partition(":")
        door, body = drive.Door(provider, a.timeout), json.loads(body) if body else {}
        if body:
            drive.check_switch(door, {**head, "model": door.model}, {"id": "retrieval-switch", "messages": [*system, {"role": "user", "content": items[0]["text"]}]},
                               [{"name": name, "body": body}])
        for kind in a.head or retrieval.HEADS:
            for nudge in (False, True)[:1 if a.no_nudge else 2]:
                h, s = retrieval.dress(head, system, kind, nudge)
                arms.append({"name": f"{name}{'+nudge' if nudge else ''}/{kind}", "kind": kind, "door": door, "body": body, "head": {**h, "model": door.model}, "system": s})
    done = set()
    if os.path.exists(a.out):
        with open(a.out) as f:
            done = {(r["arm"], r["id"], r["sample"]) for r in map(json.loads, f) if "outcome" in r}
    bad = 0
    # One arm at a time inside a round: another arm has another prefix, and a switch costs a full prefill.
    todo = [(arm, i, n) for n in range(a.samples) for arm in arms for i in items if (arm["name"], i["id"], n) not in done]
    with open(a.out, "a") as out, concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool:
        jobs = {pool.submit(sample, arm, i, n, a.max_tokens): (arm["name"], i["id"], n) for arm, i, n in todo}
        for k, j in enumerate(concurrent.futures.as_completed(jobs), 1):
            arm, iid, n = jobs[j]
            try:
                r = j.result()
                line = f"{r['outcome']} {r['sources'] or r['route'] or ''} ({r['seconds']} s)"
            except Exception as e:  # a lost sample is a row of its own and is taken again on a re-run
                bad += 1
                r = {"kind": "retrieval", "arm": arm, "id": iid, "sample": n, "error": f"{type(e).__name__}: {e}"}
                line = r["error"]
            out.write(json.dumps(r, ensure_ascii=False) + "\n")
            out.flush()
            print(f"[{k}/{len(jobs)}] {arm} {iid} #{n}: {line}", file=sys.stderr)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
