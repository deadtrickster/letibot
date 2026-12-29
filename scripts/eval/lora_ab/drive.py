#!/usr/bin/env python3
"""Send every prefix to one or two arms, play the tools for up to 4 model turns, classify each sample.

    drive.py --cases DIR --out results.jsonl [--samples 3] [--arm base] [--arm 'adapter={"lora":[{"id":0,"scale":1.0}]}']
             [--provider qwen4 | --url URL --model ID] [--kind K] [--only SUBSTR] [--limit N] [--concurrency 2]

An arm is a name, or name=JSON merged into each request body. The url, the model and the key are read
from providers.toml here; the key goes into the request header and nowhere else. No temperature is
sent, as in production, so the server's own sampling applies. Finished samples are kept on a re-run.
"""
import argparse
import collections
import concurrent.futures
import itertools
import json
import math
import os
import random
import sys
import threading
import time
import tomllib
import urllib.error
import urllib.request
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import classify  # noqa: E402
import gen  # noqa: E402

MAX_CONCURRENCY = 2


class Door:
    """One endpoint. A box that restarts or loads answers 502 or 503 (429: full), or drops the connection, and no router hides that:
    such a request is sent again after 1, 2, 4 .. 30 s for up to `patience` seconds. No answer had begun by then,
    since these requests do not stream. A timeout may have run, so it is not sent again."""
    patience = 300

    def __init__(self, name, timeout, url=None, model=None):
        """A door from providers.toml, or with `url` a test server that needs no key and is given none."""
        self.timeout, self._key, self.local = timeout, None, threading.local()
        if url:
            self.url, self.model, self.root = url, model, url.split("/v1/")[0]
            return
        base = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
        with open(os.path.join(base, "letibot", "providers.toml"), "rb") as f:
            p = tomllib.load(f)["provider"][name]
        self.url, self.model, self._key = p["url"], p["model"], p.get("key")
        self.root = self.url.split("/v1/")[0]

    def ask(self, url, body=None):
        h = {"Content-Type": "application/json", "X-Llama-Priority": "batch", "X-Request-Class": "agent"}
        if self._key:
            h["Authorization"] = f"Bearer {self._key}"
        req = urllib.request.Request(url, None if body is None else json.dumps(body).encode(), h)
        waited, wait = 0, 1
        while True:
            try:
                r = urllib.request.urlopen(req, timeout=self.timeout)
                break
            except urllib.error.HTTPError as e:
                why, lost = str(e.code), f"HTTP {e.code}: {e.read().decode('utf-8', 'replace')[:300]}"
                again = e.code in (429, 502, 503)
            except (urllib.error.URLError, ConnectionError) as e:
                cause = getattr(e, "reason", e)
                why, lost = type(cause).__name__, f"no answer: {type(cause).__name__}"
                again = isinstance(cause, ConnectionError)
            if not again or waited + wait > self.patience:
                raise RuntimeError(lost + (f" after {len(self.tally())} resends" if again else "")) from None
            print(f"resend in {wait} s: {why}", file=sys.stderr, flush=True)
            self.tally().append(why)
            time.sleep(wait)
            waited, wait = waited + wait, min(2 * wait, 30)
        with r:
            return json.load(r)

    def tally(self):
        if not hasattr(self.local, "resent"):
            self.local.resent = []
        return self.local.resent

    def resent(self):
        """What this thread sent again since the last call, by cause. A resend is no failure of the sample."""
        out = dict(collections.Counter(self.tally()))
        self.tally().clear()
        return out

    def chat(self, body):
        return self.ask(self.url, body)


def request(head, case, arm, messages, seed, cap):
    body = {k: v for k, v in head.items() if k not in ("stream", "stream_options", "return_progress")}
    # Arms must not share a server-side prompt cache entry: the adapter changes the cached state.
    body.update(messages=messages, seed=seed, max_tokens=min(cap, head.get("max_tokens", cap)),
                prompt_cache_key=f"lora-ab-{arm['name']}-{case['id']}")
    body.update(arm["body"])
    return body


def sample(door, head, case, arm, n, a):
    door.resent()
    seed = zlib.crc32(f"{case['id']}/{n}".encode())
    out = {"arm": arm["name"], "id": case["id"], "sample": n, "kind": case["kind"], "form": case["form"],
           "vary": case["vary"], "wording": case["wording"], "pad": case["pad"]}
    world, _ = gen.replay(case)
    judge = classify.Judge(case, world)
    messages, new, started, tokens = list(case["messages"]), [], time.monotonic(), 0
    how = "steps"
    for turn in range(a.steps):
        r = door.chat(request(head, case, arm, messages, seed + turn, a.max_tokens))
        choice = r["choices"][0]
        msg = {k: v for k, v in choice["message"].items() if k in ("role", "content", "reasoning_content", "tool_calls") and v is not None}
        msg.setdefault("content", None)
        tokens += r.get("usage", {}).get("completion_tokens", 0)
        if turn == 0:
            out["prompt_tokens"] = r.get("usage", {}).get("prompt_tokens")
        messages.append(msg)
        new.append(msg)
        calls = msg.get("tool_calls") or []
        if not calls:
            how = "length" if choice.get("finish_reason") == "length" else "ended"
            break
        for c in calls:
            try:
                args = json.loads(c["function"]["arguments"])
            except ValueError:
                args = None
            reply = world.call(c["function"]["name"], args)
            res = {"role": "tool", "tool_call_id": c["id"], "content": reply.text}
            messages.append(res)
            new.append(res)
            if not judge.done:
                judge.saw(c["function"]["name"], args, reply)
        if judge.done:
            break
    judge.finish(how, str(new[-1].get("content") or ""))
    out.update(outcome=judge.outcome, reason=judge.reason, route=judge.route, repeats=judge.repeats, first=judge.first,
               turns=sum(m["role"] == "assistant" for m in new), completion_tokens=tokens,
               seconds=round(time.monotonic() - started, 1), resent=door.resent(), transcript=new)
    return out


def first_token(door, head, case, arm):
    body = request(head, case, arm, case["messages"], 1, 1)
    body.update(max_tokens=1, temperature=0, logprobs=True, top_logprobs=10)
    top = door.chat(body)["choices"][0]["logprobs"]["content"][0]["top_logprobs"]
    return {t["token"]: t["logprob"] for t in top}


def gap(a, b):
    """Total variation over the listed tokens. Logprobs of rare tokens shift with every new prefill, so they carry no weight here."""
    return sum(abs(math.exp(a.get(t, -99)) - math.exp(b.get(t, -99))) for t in a.keys() | b.keys()) / 2


def check_switch(door, head, case, arms):
    """An arm with its own body must move the model, and the plain arm must be the same afterwards."""
    plain = arms[0] if len(arms) > 1 else {"name": "base", "body": {}}
    special = [x for x in arms if x["body"] and x is not plain]
    loaded = None
    for arm in special:
        if "lora" in arm["body"]:
            loaded = door.ask(door.root + "/lora-adapters")
            have = {x["id"] for x in loaded}
            missing = [x["id"] for x in arm["body"]["lora"] if x["id"] not in have]
            if missing:
                raise SystemExit(f"arm {arm['name']}: the server has no adapter {missing}; it lists {sorted(have)}")
        one, two, three = (first_token(door, head, case, x) for x in (plain, arm, plain))
        moved, back = gap(one, two), gap(one, three)
        print(f"switch check {arm['name']}: moved {moved:.4f}, base before/after {back:.4f}", file=sys.stderr)
        if moved < 1e-3 or moved <= 2 * back:
            raise SystemExit(f"arm {arm['name']}: its request body does not change the model's answer")
    return loaded


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--cases", required=True, help="gen.py's --out")
    p.add_argument("--out", required=True)
    p.add_argument("--provider", default="qwen4")
    p.add_argument("--url", help="a test server's chat endpoint, in place of --provider; no key is sent")
    p.add_argument("--model", default="qwen4-35b-a3b", help="with --url")
    p.add_argument("--arm", action="append")
    p.add_argument("--samples", type=int, default=3)
    p.add_argument("--steps", type=int, default=4)
    p.add_argument("--max-tokens", type=int, default=8192, help="per model turn; production allows 32768")
    p.add_argument("--concurrency", type=int, default=2)
    p.add_argument("--kind", default="")
    p.add_argument("--only", default="")
    p.add_argument("--limit", type=int, help="this many prefixes, drawn evenly over the kinds")
    p.add_argument("--timeout", type=int, default=900)
    a = p.parse_args()
    if not 1 <= a.concurrency <= MAX_CONCURRENCY:
        p.error(f"--concurrency is 1 to {MAX_CONCURRENCY}: the server also carries production")
    arms = []
    for spec in a.arm or ["base"]:
        name, _, body = spec.partition("=")
        arms.append({"name": name, "body": json.loads(body) if body else {}})
    with open(os.path.join(a.cases, "head.json")) as f:
        head = json.load(f)
    with open(os.path.join(a.cases, "cases.jsonl")) as f:
        cases = [c for c in map(json.loads, f) if a.kind in c["kind"] and a.only in c["id"]]
    if a.limit:
        random.Random(1229).shuffle(cases)
        seen = {}
        for c in cases:
            c["turn"] = seen[c["kind"]] = seen.get(c["kind"], 0) + 1
        cases = sorted(cases, key=lambda c: c["turn"])[:a.limit]
    if not cases:
        p.error("no case matches")
    door = Door(a.provider, a.timeout, a.url, a.model)
    head["model"] = door.model
    check_switch(door, head, cases[0], arms)
    done = set()
    if os.path.exists(a.out):
        with open(a.out) as f:
            done = {(r["arm"], r["id"], r["sample"]) for r in map(json.loads, f) if "outcome" in r}
    # One arm at a time: the server cannot batch two adapter scales, and a switch clears its cache.
    todo = [(c, arm, n) for n in range(a.samples) for arm in arms for c in cases if (arm["name"], c["id"], n) not in done]
    print(f"{len(cases)} prefixes, {len(todo)} samples to run, {len(done)} kept", file=sys.stderr)
    bad = i = 0
    with open(a.out, "a") as out, concurrent.futures.ThreadPoolExecutor(a.concurrency) as pool:
        for _, block in itertools.groupby(todo, key=lambda x: (x[2], x[1]["name"])):
            jobs = {pool.submit(sample, door, head, c, arm, n, a): (c["id"], arm["name"], n) for c, arm, n in block}
            for j in concurrent.futures.as_completed(jobs):
                i += 1
                cid, arm, n = jobs[j]
                try:
                    r = j.result()
                    line = f"{r['outcome']} {r['reason'] or r['route'] or ''} ({r['turns']} turns, {r['seconds']} s)"
                except Exception as e:  # a lost sample is a row of its own and is taken again on a re-run
                    bad += 1
                    r = {"arm": arm, "id": cid, "sample": n, "error": f"{type(e).__name__}: {e}"}
                    line = r["error"]
                out.write(json.dumps(r, ensure_ascii=False) + "\n")
                out.flush()
                print(f"[{i}/{len(todo)}] {arm} {cid} #{n}: {line}", file=sys.stderr, flush=True)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
