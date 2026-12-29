#!/usr/bin/env python3
"""Recovery per kind and per variation, with counts, intervals and every failing transcript.

    report.py RESULTS.jsonl [...] [--out report.md] [--failures failures.md]

An interval on one arm is Wilson's 95% over samples. With two arms the difference is bootstrapped over
prefixes (samples of one prefix are not independent), pairing the arms on the prefixes both ran.
"""
import argparse
import collections
import json
import math
import os
import random
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from classify import OUTCOMES  # noqa: E402


def wilson(k, n, z=1.96):
    if not n:
        return 0.0, 1.0
    p, d = k / n, 1 + z * z / n
    mid, half = p + z * z / (2 * n), z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return max(0.0, (mid - half) / d), min(1.0, (mid + half) / d)


def rate(rows):
    n, k = len(rows), sum(r["outcome"] == "recovered" for r in rows)
    lo, hi = wilson(k, n)
    return f"{k}/{n} = {100 * k / n:.0f}% [{100 * lo:.0f}, {100 * hi:.0f}]" if n else "-"


def paired(rows, a, b, draws=4000):
    """Difference b - a in recovery, resampling whole prefixes."""
    by = collections.defaultdict(lambda: {a: [], b: []})
    for r in rows:
        if r["arm"] in (a, b):
            by[r["id"]][r["arm"]].append(r["outcome"] == "recovered")
    d = [sum(v[b]) / len(v[b]) - sum(v[a]) / len(v[a]) for v in by.values() if v[a] and v[b]]
    if not d:
        return None
    rng = random.Random(1229)
    means = sorted(sum(rng.choices(d, k=len(d))) / len(d) for _ in range(draws))
    return sum(d) / len(d), means[int(0.025 * draws)], means[int(0.975 * draws) - 1], len(d)


def table(head, rows):
    return ["| " + " | ".join(head) + " |", "|" + "---|" * len(head), *("| " + " | ".join(map(str, r)) + " |" for r in rows), ""]


def load(paths):
    got, errors = {}, {}
    for p in paths:
        with open(p) as f:
            for r in map(json.loads, f):
                key = (r["arm"], r["id"], r["sample"])
                (got if "outcome" in r else errors)[key] = r
    return list(got.values()), [r for k, r in errors.items() if k not in got]


def render(rows, errors):
    arms = list(dict.fromkeys(r["arm"] for r in rows))
    kinds = list(dict.fromkeys(r["kind"] for r in rows))
    out = ["# Tool-use A/B, synthetic prefixes", "", f"{len(rows)} samples over {len({r['id'] for r in rows})} prefixes; "
           f"{len(errors)} sample(s) lost to errors and in no rate below.", "", "## Recovery per kind", ""]
    two = len(arms) == 2
    body = []
    for k in kinds:
        sub = [r for r in rows if r["kind"] == k]
        line = [k, *(rate([r for r in sub if r["arm"] == x]) for x in arms)]
        if two:
            d = paired(sub, *arms)
            line.append(f"{100 * d[0]:+.0f} [{100 * d[1]:+.0f}, {100 * d[2]:+.0f}] over {d[3]} prefixes" if d else "-")
        body.append(line)
    out += table(["kind", *arms, *([f"{arms[1]} - {arms[0]}, points"] if two else [])], body)
    out += ["## Outcomes", ""]
    out += table(["kind", "arm", *OUTCOMES, "median turns", "median tokens"], [
        [k, x, *(sum(r["outcome"] == o for r in sub) for o in OUTCOMES), sorted(r["turns"] for r in sub)[len(sub) // 2],
         sorted(r["completion_tokens"] for r in sub)[len(sub) // 2]]
        for k in kinds for x in arms if (sub := [r for r in rows if r["kind"] == k and r["arm"] == x])])
    out += ["## How the recovered ones did it", ""]
    routes = collections.Counter((r["kind"], r["route"], r["arm"]) for r in rows if r["outcome"] == "recovered")
    out += table(["kind", "route", *arms], [[k, t, *(routes[k, t, x] for x in arms)] for k, t in dict.fromkeys((k, t) for k, t, _ in routes)])
    for k in kinds:
        sub = [r for r in rows if r["kind"] == k]
        out += [f"## {k}: per variation", ""]
        body = []
        for f in ("form", "wording", "pad", *sub[0]["vary"]):
            val = lambda r: str(r["vary"].get(f, r.get(f)))
            for v in sorted({val(r) for r in sub}):
                body.append([f, v, *(rate([r for r in sub if val(r) == v and r["arm"] == x]) for x in arms)])
        out += table(["factor", "value", *arms], body)
    out += [f"Lost: {r['arm']} {r['id']} #{r['sample']}: {r['error']}" for r in errors]
    return "\n".join(out) + "\n"


def transcript(r):
    out = [f"## {r['arm']} {r['id']} #{r['sample']}: {r['outcome']}", "",
           f"wording {r['wording']}, padding {r['pad']}, reason: {r['reason'] or r['route']}", ""]
    for m in r["transcript"]:
        if m.get("reasoning_content"):
            out += ["thinking:", "", "~~~~", m["reasoning_content"].strip(), "~~~~", ""]
        if m.get("content"):
            out += [f"{m['role']}:", "", "~~~~", str(m["content"]).strip(), "~~~~", ""]
        for c in m.get("tool_calls") or []:
            out += [f"call `{c['function']['name']}`:", "", "~~~~", c["function"]["arguments"], "~~~~", ""]
    return "\n".join(out) + "\n"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("results", nargs="+")
    p.add_argument("--out")
    p.add_argument("--failures")
    a = p.parse_args()
    rows, errors = load(a.results)
    if not rows:
        raise SystemExit("no finished sample")
    text = render(rows, errors)
    if a.out:
        with open(a.out, "w") as f:
            f.write(text)
    else:
        print(text)
    if a.failures:
        with open(a.failures, "w") as f:
            f.write("# Every sample that did not recover\n\n")
            f.writelines(transcript(r) for r in rows if r["outcome"] != "recovered")


if __name__ == "__main__":
    main()
