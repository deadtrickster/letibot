#!/usr/bin/env python3
"""Play each arm from the cut points of replay.py and compare it with what the session did.

    drive_replay.py --points DIR/points.jsonl --out results.jsonl [--provider qwen4 | --url URL --model ID] [--samples 2] [--stuck-samples 2] [--arm base]
                    [--arm 'adapter={"lora":[{"id":0,"scale":1.0}]}'] [--kind SUBSTR] [--real stuck] [--limit N] [--block 16] [--until HH:MM] [--cells N] [--concurrency 1]

An edit is played for up to 4 turns over the file the transcript shows, and stops where a reply would need
what the transcript does not show. Any other kind is judged on its first turn. The samples of one point
are taken in a row, so they share the prefill of its long prefix. Arms never run at the same time: the
server cannot batch two adapter scales, and a switch clears its cache. They take turns in blocks of points,
so a run stopped by --until has both arms on nearly the same points.
"""
import argparse
import collections
import concurrent.futures
import contextlib
import datetime
import itertools
import json
import os
import sys
import threading
import time
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import drive  # noqa: E402
import replay  # noqa: E402
import state  # noqa: E402


def turn(door, p, arm, messages, seed, cap, end):
    if time.time() >= end:
        raise TimeoutError("--until is over")
    r = door.chat(drive.request({"model": door.model, "tools": p["tools"], "priority": "background", "max_tokens": cap}, p, arm, messages, seed, cap))
    choice = r["choices"][0]
    msg = {k: v for k, v in choice["message"].items() if k in ("role", "content", "reasoning_content", "tool_calls") and v is not None}
    msg.setdefault("content", None)
    calls = [(c["id"], c["function"]["name"], state.arguments(c["function"]["arguments"])) for c in msg.get("tool_calls") or []]
    return msg, calls, choice.get("finish_reason") == "length", {**r["usage"], "timings": r.get("timings") or {}}


def play(p, ask):
    """(verdict, detail, done, stop, new messages, usages) of one sample; `ask(messages, n)` is a model turn."""
    messages, new, usages, verdict, detail, tried = list(p["messages"]), [], [], None, None, False
    world = None
    if p.get("file"):
        f = p["file"]
        world = state.World(p["root"], f["path"], f["text"], {int(n): t for n, t in f["shown"].items()})
    for n in range(replay.STEPS):
        msg, calls, cut, usage = ask(messages, n)
        usages.append(usage)
        messages.append(msg)
        new.append(msg)
        if cut:
            return (verdict or "wrong"), (detail if verdict else "hits the token cap"), False if verdict else None, "token cap", new, usages
        if n == 0:
            verdict, detail = replay.first(p, [c[1:] for c in calls], bool(msg["content"]))
            if verdict == "wrong" or not world:
                return verdict, detail, None, "first turn", new, usages
        if not calls:
            return verdict, detail, False if tried else None, "ended", new, usages
        lost = False
        for i, tool, args in calls:
            reply = world.call(tool, args)
            lost |= world.unknown
            if tool in ("edit", "write") and not world.unknown:
                tried = True
                if reply.ok:
                    return verdict, detail, True, "done", new, usages
            res = {"role": "tool", "tool_call_id": i, "content": reply.text}
            messages.append(res)
            new.append(res)
        if lost:
            return verdict, detail, None, "state unknown", new, usages
    return verdict, detail, False if tried else None, "steps", new, usages


class Room:
    """Keeps the prefixes in flight within the server's shared pool; one alone always goes."""

    def __init__(self, cells):
        self.cells, self.held, self.cond = cells, [], threading.Condition()

    @contextlib.contextmanager
    def take(self, n):
        with self.cond:
            self.cond.wait_for(lambda: not self.held or sum(self.held) + n <= self.cells)
            self.held.append(n)
        try:
            yield
        finally:
            with self.cond:
                self.held.remove(n)
                self.cond.notify_all()


def sample(door, p, arm, n, cap, end=float("inf")):
    door.resent()
    started, seed = time.monotonic(), zlib.crc32(f"{p['id']}/{n}".encode())
    verdict, detail, done, stop, new, usages = play(p, lambda messages, i: turn(door, p, arm, messages, seed + i, cap, end))
    return {"kind": "replay", "arm": arm["name"], "id": p["id"], "sample": n, "fault": p["kind"], "from": p["family"], "session": zlib.crc32(p["session"].encode()), "real": p["real"], "real_detail": p["real_detail"],
            "outcome": replay.outcome(verdict, done, stop == "state unknown"), "first": verdict, "reason": detail, "stop": stop, "turns": len(usages), "prompt_tokens": usages[0]["prompt_tokens"], "cached_tokens": (usages[0].get("prompt_tokens_details") or {}).get("cached_tokens"),
            "prompt_per_second": round(usages[0]["timings"].get("prompt_per_second") or 0), "completion_tokens": sum(u["completion_tokens"] for u in usages), "resent": door.resent(), "seconds": round(time.monotonic() - started, 1), "transcript": new}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--points", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--provider", default="qwen4")
    p.add_argument("--arm", action="append")
    p.add_argument("--samples", type=int, default=2)
    p.add_argument("--stuck-samples", type=int, help="the same where the session got stuck")
    p.add_argument("--url", help="a test server's chat endpoint, in place of --provider; no key is sent")
    p.add_argument("--model", default="qwen4-35b-a3b", help="with --url")
    p.add_argument("--kind", default="")
    p.add_argument("--limit", type=int, help="this many points, drawn evenly over kind, source model and real outcome")
    p.add_argument("--shortest", action="store_true", help="shortest prefixes first, not rounds over the kinds")
    p.add_argument("--real", default="", choices=("", "stuck", "recovered"), help="only points where the session ended so")
    p.add_argument("--block", type=int, default=16, help="points an arm takes before the other arm has them")
    p.add_argument("--until", help="HH:MM, past already if less than 12 h ago: no model turn starts later")
    p.add_argument("--cells", type=int, default=10**9, help="tokens the points in flight may hold together, answers included")
    p.add_argument("--concurrency", type=int, default=1)
    p.add_argument("--max-tokens", type=int, default=8192)
    p.add_argument("--timeout", type=int, default=1800)
    a = p.parse_args()
    if not 1 <= a.concurrency <= drive.MAX_CONCURRENCY:
        p.error(f"--concurrency is 1 to {drive.MAX_CONCURRENCY}: the servers also carry production")
    with open(a.points) as f:
        cases = [c for c in map(json.loads, f) if a.kind in c["kind"] and a.real in c["real"]]
    seen = collections.Counter()
    for c in sorted(cases, key=lambda c: c["tokens"]):
        cell = (c["kind"], c["family"], c["real"])
        seen[cell] += 1
        c["nth"] = seen[cell]
    # The rare stuck points first, then rounds over the cells, short prefixes first: a run stopped early still covers all of them.
    cases = sorted(cases, key=lambda c: (c["real"] != "stuck", c.get("round", 0), c["tokens"]) if a.shortest else (c["real"] != "stuck", c["nth"], c["kind"], c["family"], c["real"]))[:a.limit]
    end = float("inf")
    if a.until:
        now = datetime.datetime.now()
        at = now.replace(hour=int(a.until[:2]), minute=int(a.until[3:]), second=0)
        end = (at if at > now - datetime.timedelta(hours=12) else at + datetime.timedelta(days=1)).timestamp()
    arms = []
    for spec in a.arm or ["base"]:
        name, _, body = spec.partition("=")
        arms.append({"name": name, "body": json.loads(body) if body else {}})
    door = drive.Door(a.provider, a.timeout, a.url, a.model)
    if any(x["body"] for x in arms):
        small = min(cases, key=lambda c: c["tokens"])
        drive.check_switch(door, {"model": door.model, "tools": small["tools"], "priority": "background"}, small, arms)
    done = set()
    if os.path.exists(a.out):
        with open(a.out) as f:
            done = {(r["arm"], r["id"], r["sample"]) for r in map(json.loads, f) if "outcome" in r}
    blocks = [g[i:i + a.block] for stuck in (True, False) for g in [[c for c in cases if (c["real"] == "stuck") == stuck]] for i in range(0, len(g), a.block)]
    many = lambda c: a.stuck_samples if c["real"] == "stuck" and a.stuck_samples else a.samples
    todo = [(arm, c, [n for n in range(many(c)) if (arm["name"], c["id"], n) not in done]) for block in blocks for arm in arms for c in block]
    total, lock, count = sum(len(ns) for _, _, ns in todo), threading.Lock(), collections.Counter()

    room = Room(a.cells)

    def job(arm, c, ns):
        with room.take(c["tokens"] + a.max_tokens):
            play_all(arm, c, ns)

    def play_all(arm, c, ns):
        for n in ns:
            if time.time() >= end or count["row"] >= 3:
                count["late"] += 1
                continue
            try:
                r = sample(door, c, arm, n, a.max_tokens, end)
                line = f"{r['outcome']}, {r['reason'] or '-'}, {r['stop']} ({r['turns']} turns, {r['prompt_tokens']} tokens, {r['cached_tokens']} cached, {r['prompt_per_second']}/s, {r['seconds']} s)"
            except Exception as e:  # a lost sample is a row of its own and is taken again on a re-run
                r = {"kind": "replay", "arm": arm["name"], "id": c["id"], "sample": n, "error": f"{type(e).__name__}: {e}"}
                line = r["error"]
            with lock:
                count["done"] += 1
                count["bad"] += "error" in r
                count["row"] = count["row"] + 1 if "error" in r else 0  # three lost in a row: the server is down
                out.write(json.dumps(r, ensure_ascii=False) + "\n")
                out.flush()
                print(f"[{count['done']}/{total}] {arm['name']} {c['kind']} from {c['family']}, session {c['real']}, {c['id']} #{n}: {line}", file=sys.stderr, flush=True)

    with open(a.out, "a") as out, concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool:
        for _, block in itertools.groupby((x for x in todo if x[2]), key=lambda x: x[0]["name"]):
            for j in [pool.submit(job, *x) for x in block]:
                j.result()
    if count["late"]:
        print(f"{count['late']} samples not taken: {'three errors in a row' if count['row'] >= 3 else a.until}", file=sys.stderr)
    sys.exit(1 if count["bad"] or count["late"] else 0)


if __name__ == "__main__":
    main()
