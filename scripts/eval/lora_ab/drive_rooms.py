#!/usr/bin/env python3
"""Give the same room tasks to each shape of the room tool and judge the first model turn.

    drive_rooms.py --cases DIR --out room.jsonl --model qwen4 [--model 'qwen4-lora=qwen4:{"lora":[{"id":0,"scale":1.0}]}']
                   [--shape one] [--samples 3] [--only SUBSTR] [--concurrency 2] [--cost-only]

DIR is gen.py's --out: its head and system messages are used as they stand, with the room tool replaced
in place. A model is a provider of providers.toml, or NAME=PROVIDER[:JSON merged into each request].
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
import rooms  # noqa: E402


def body_of(head, model, shape, task, system, cap, seed):
    case = {"id": f"room-{shape}"}
    arm = {"name": model["name"], "body": model["body"]}
    h = {**head, "model": model["door"].model, "tools": rooms.with_shape(head["tools"], shape)}
    messages = rooms.messages(task, shape, system) if shape else rooms.messages(task, "one", system)
    return drive.request(h, case, arm, messages, seed, cap)


def cost(head, model, system):
    """What each shape adds to the prompt, as the server counts it: the same request with and without it."""
    ask = {"turns": [rooms.op("Say ok.")]}
    rows, bare = [], None
    today = next(t for t in head["tools"] if t["function"]["name"] == "room")
    for shape in (None, *rooms.SHAPES):
        n = model["door"].chat(body_of(head, model, shape, ask, system, 1, 1))["usage"]["prompt_tokens"]
        bare = n if shape is None else bare
        if shape:
            defs = rooms.tools(shape, today)
            rows.append({"cost": shape, "model": model["name"], "tools": len(defs), "tokens": n - bare, "head_tokens": n,
                         "bytes": len(json.dumps(defs, ensure_ascii=False).encode())})
    return rows


def sample(head, model, shape, task, system, n, cap):
    started = time.monotonic()
    r = model["door"].chat(body_of(head, model, shape, task, system, cap, zlib.crc32(f"{task['id']}/{n}".encode())))
    choice = r["choices"][0]
    msg = {k: v for k, v in choice["message"].items() if k in ("role", "content", "reasoning_content", "tool_calls") and v is not None}
    calls = []
    for c in msg.get("tool_calls") or []:
        try:
            calls.append((c["function"]["name"], json.loads(c["function"]["arguments"])))
        except ValueError:
            calls.append((c["function"]["name"], None))
    outcome, detail = rooms.judge(task, calls)
    if choice.get("finish_reason") == "length":
        outcome, detail = "hit the token cap", None
    return {"kind": "room_schema", "arm": f"{model['name']}/{shape}", "model": model["name"], "shape": shape, "id": task["id"],
            "group": task["group"], "sample": n, "outcome": outcome, "reason": detail, "completion_tokens": r["usage"]["completion_tokens"],
            "seconds": round(time.monotonic() - started, 1), "transcript": [msg]}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--cases", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--model", action="append", required=True)
    p.add_argument("--shape", action="append", choices=rooms.SHAPES)
    p.add_argument("--samples", type=int, default=3)
    p.add_argument("--only", default="")
    p.add_argument("--concurrency", type=int, default=2)
    p.add_argument("--max-tokens", type=int, default=8192)
    p.add_argument("--timeout", type=int, default=900)
    p.add_argument("--cost-only", action="store_true")
    a = p.parse_args()
    if not 1 <= a.concurrency <= drive.MAX_CONCURRENCY:
        p.error(f"--concurrency is 1 to {drive.MAX_CONCURRENCY}: the servers also carry production")
    with open(os.path.join(a.cases, "head.json")) as f:
        head = json.load(f)
    with open(os.path.join(a.cases, "cases.jsonl")) as f:
        system = [m for m in json.loads(f.readline())["messages"] if m["role"] == "system"]
    models = []
    for spec in a.model:
        name, _, rest = spec.partition("=")
        provider, _, body = (rest or name).partition(":")
        models.append({"name": name, "body": json.loads(body) if body else {}, "door": drive.Door(provider, a.timeout)})
    tasks = [t for t in rooms.tasks() if a.only in t["id"]]
    done, costed = set(), set()
    if os.path.exists(a.out):
        with open(a.out) as f:
            for r in map(json.loads, f):
                if "cost" in r:
                    costed.add(r["model"])
                elif "outcome" in r:
                    done.add((r["arm"], r["id"], r["sample"]))
    bad = 0
    with open(a.out, "a") as out:
        def put(row):
            out.write(json.dumps(row, ensure_ascii=False) + "\n")
            out.flush()
        for m in models:
            if m["body"]:
                h = {**head, "model": m["door"].model}
                case = {"id": "room-switch", "messages": rooms.messages(tasks[0], "one", system)}
                drive.check_switch(m["door"], h, case, [m])
            if m["name"] not in costed:
                for row in cost(head, m, system):
                    put(row)
                    print(f"{row['model']} {row['cost']}: {row['tools']} tool(s), {row['bytes']} bytes, {row['tokens']} tokens", file=sys.stderr)
            if a.cost_only:
                continue
            # One shape at a time inside a round: the tools stand early in the prompt, so a change of shape costs a full prefill.
            todo = [(s, t, n) for n in range(a.samples) for s in (a.shape or rooms.SHAPES) for t in tasks if (f"{m['name']}/{s}", t["id"], n) not in done]
            with concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool:
                jobs = {pool.submit(sample, head, m, s, t, system, n, a.max_tokens): (s, t["id"], n) for s, t, n in todo}
                for i, j in enumerate(concurrent.futures.as_completed(jobs), 1):
                    s, tid, n = jobs[j]
                    try:
                        r = j.result()
                        line = f"{r['outcome']} {r['reason'] or ''} ({r['seconds']} s)"
                    except Exception as e:  # a lost sample is a row of its own and is taken again on a re-run
                        bad += 1
                        r = {"kind": "room_schema", "arm": f"{m['name']}/{s}", "id": tid, "sample": n, "error": f"{type(e).__name__}: {e}"}
                        line = r["error"]
                    put(r)
                    print(f"[{i}/{len(jobs)}] {m['name']}/{s} {tid} #{n}: {line}", file=sys.stderr)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
