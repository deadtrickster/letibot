#!/usr/bin/env python3
"""Recovery per kind and per variation, with counts, intervals and every failing transcript.

    report.py RESULTS.jsonl [...] [--out report.md] [--failures failures.md]

RESULTS may mix the files of drive.py, drive_rooms.py, probe_schema.py and drive_retrieval.py; each kind has its section.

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
from retrieval import WANTS_LOOKUP  # noqa: E402

GOOD = ("recovered", "correct")


def wilson(k, n, z=1.96):
    if not n:
        return 0.0, 1.0
    p, d = k / n, 1 + z * z / n
    mid, half = p + z * z / (2 * n), z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return max(0.0, (mid - half) / d), min(1.0, (mid + half) / d)


def good(r):
    return r["outcome"] in GOOD


def rate(rows, hit=good):
    n, k = len(rows), sum(bool(hit(r)) for r in rows)
    lo, hi = wilson(k, n)
    return f"{k}/{n} = {100 * k / n:.0f}% [{100 * lo:.0f}, {100 * hi:.0f}]" if n else "-"


def paired(rows, a, b, draws=4000, hit=good):
    """Difference b - a in the rate of `hit`, resampling whole prefixes."""
    by = collections.defaultdict(lambda: {a: [], b: []})
    for r in rows:
        if r["arm"] in (a, b):
            by[r["id"]][r["arm"]].append(bool(hit(r)))
    d = [sum(v[b]) / len(v[b]) - sum(v[a]) / len(v[a]) for v in by.values() if v[a] and v[b]]
    if not d:
        return None
    rng = random.Random(1229)
    means = sorted(sum(rng.choices(d, k=len(d))) / len(d) for _ in range(draws))
    return sum(d) / len(d), means[int(0.025 * draws)], means[int(0.975 * draws) - 1], len(d)


def table(head, rows):
    return ["| " + " | ".join(head) + " |", "|" + "---|" * len(head), *("| " + " | ".join(map(str, r)) + " |" for r in rows), ""]


def points(d):
    return f"{100 * d[0]:+.0f} [{100 * d[1]:+.0f}, {100 * d[2]:+.0f}]" if d else "-"


def load(paths):
    """(finished samples, lost samples, schema costs, probe answers)"""
    got, errors, costs, probes = {}, {}, {}, {}
    for p in paths:
        with open(p) as f:
            for r in map(json.loads, f):
                if "cost" in r:
                    costs[r["model"], r["cost"]] = r
                    continue
                if "probe" in r:
                    probes[r["provider"], r["probe"], r["tool_choice"]] = r
                    continue
                key = (r["arm"], r["id"], r["sample"])
                (got if "outcome" in r else errors)[key] = r
    return list(got.values()), [r for k, r in errors.items() if k not in got], list(costs.values()), list(probes.values())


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
            line.append(f"{points(d)} over {d[3]} prefixes" if d else "-")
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


SHAPE_NAMES = {"one": "one tool (today)", "split": "five tools by job", "verbs": "one tool per verb", "oneof": "one tool, oneOf per verb"}


def render_rooms(rows, errors, costs, probes):
    """The room tool's schema shapes: the first model turn of each task, against today's shape."""
    out = ["# Room tool: schema shapes", "", f"{len(rows)} samples over {len({r['id'] for r in rows})} tasks; {len(errors)} lost to errors and in no rate below. "
           "A sample is correct when its first turn has the right verb, the params that verb needs with values that exist in the conversation, "
           "nothing the verb ignores, and no room call when none is right.", ""]
    models = list(dict.fromkeys(r["model"] for r in rows))
    of = lambda m, s, **kw: [r for r in rows if r["model"] == m and r["shape"] == s and all(r[k] == v for k, v in kw.items())]
    pairs = [(m, s) for m in models for s in SHAPE_NAMES if of(m, s)]
    cost = {(c["model"], c["cost"]): c for c in costs}
    body = []
    for m, s in pairs:
        c = cost.get((m, s), {})
        d = paired([r for r in rows if r["model"] == m], f"{m}/one", f"{m}/{s}") if s != "one" else None
        body.append([m, SHAPE_NAMES[s], rate(of(m, s)), points(d), *(c.get(k, "-") for k in ("tools", "bytes", "tokens"))])
    out += table(["model", "shape", "correct", "against today, points", "tools", "bytes", "head tokens"], body)
    groups = list(dict.fromkeys(r["group"] for r in rows))
    count = lambda x: f"{sum(r['outcome'] in GOOD for r in x)}/{len(x)}"
    heads = [f"{m} {s}" for m, s in pairs]
    out += ["## Per task group", "", *table(["group", *heads], [[g, *(count(of(m, s, group=g)) for m, s in pairs)] for g in groups])]
    kinds = [k for k, _ in collections.Counter(r["outcome"] for r in rows if r["outcome"] not in GOOD).most_common()]
    out += ["## Failure classes", "", *table(["class", *heads], [[k, *(len(of(m, s, outcome=k)) for m, s in pairs)] for k in kinds])]
    if probes:
        out += ["## What the server decodes under", "", "Each request asks for what the part under test forbids, so only a grammar can change the answer.", ""]
        out += table(["part of the schema", "server", "tool_choice", "verdict", "asked", "got"], [
            [r["probe"], r["provider"], r["tool_choice"], r["says"], f"`{json.dumps(r['asked'])}`", " ".join(f"`{g}`" for g in r["got"]) or "-"] for r in probes])
    out += [f"Lost: {r['arm']} {r['id']} #{r['sample']}: {r['error']}" for r in errors]
    return "\n".join(out) + "\n"


def render_retrieval(rows, errors):
    """Lookup, answer and needless-lookup rates per arm; an arm is model[+nudge]/head."""
    arms = list(dict.fromkeys(r["arm"] for r in rows))
    out = ["# Retrieval: look it up or answer from memory", "", f"{len(rows)} samples over {len({r['id'] for r in rows})} questions; {len(errors)} lost to errors "
           "and in no rate below. Every result is canned, and its answer differs from what a model could remember.", ""]
    need = [r for r in rows if r["group"] in WANTS_LOOKUP]
    stable = [r for r in rows if r["group"] == "stable"]
    slips = [r for r in rows if r["group"] in ("slip", "unclear")]
    looked, right = lambda r: r["looked"], lambda r: r["right"]
    lines = [("looked up, where it should", need, looked), ("a sensible source, where it should", need, lambda r: r["sensible"]),
             ("right answer, where it should look up", need, right), ("right answer and looked up", need, lambda r: r["right"] and r["looked"]),
             ("needless lookup on a stable fact", stable, looked), ("right answer on a stable fact", stable, right),
             ("slip read right, or one short question, early", slips, good)]
    out += table(["rate", *arms], [[name, *(rate([r for r in x if r["arm"] == a], hit) for a in arms)] for name, x, hit in lines if x])
    pairs = [(a, b) for b in arms if "+nudge" in b for a in [b.replace("+nudge", "")] if a in arms]
    if pairs:
        out += ["## What the nudge changes, points", "", *table(["rate", *(f"{b} - {a}" for a, b in pairs)], [
            [name, *(points(paired(x, a, b, hit=hit)) for a, b in pairs)] for name, x, hit in lines if x])]
    groups = list(dict.fromkeys(r["group"] for r in rows))
    of = lambda a, **kw: [r for r in rows if r["arm"] == a and all(r[k] == v for k, v in kw.items())]
    out += ["## Correct per group", "", *table(["group", *arms], [[g, *(f"{sum(map(good, x))}/{len(x)}" for a in arms for x in [of(a, group=g)])] for g in groups])]
    kinds = [k for k, _ in collections.Counter((r["group"], r["outcome"]) for r in rows if not good(r)).most_common()]
    out += ["## Failure classes", "", *table(["group", "class", *arms], [[g, k, *(len(of(a, group=g, outcome=k)) for a in arms)] for g, k in sorted(kinds, key=lambda x: groups.index(x[0]))])]
    used = collections.Counter((r["group"], s, r["arm"]) for r in rows for s in set(r["sources"]))
    out += ["## Sources tried, samples", "", *table(["group", "tool", *arms], [[g, s, *(used[g, s, a] for a in arms)] for g, s in sorted({k[:2] for k in used})])]
    if slips:
        middle = lambda x: sorted(x)[len(x) // 2] if x else "-"
        out += ["## Slips and unclear asks: before the first act or question", "", *table(["arm", "group", "acted", "asked", "neither", "median tokens", "most tokens"], [
            [a, g, *(sum(r["route"] == k for r in x) for k in ("acted", "asked", None)), middle(t), max(t, default="-")]
            for a in arms for g in ("slip", "unclear") for x in [of(a, group=g)] if x for t in [[r["tokens_before"] for r in x if r["tokens_before"]]]])]
    out += [f"Lost: {r['arm']} {r['id']} #{r['sample']}: {r['error']}" for r in errors]
    return "\n".join(out) + "\n"


def render_real(rows, errors):
    """The next turn at real refusals: hard points, where the session itself went wrong, apart from the others."""
    arms = list(dict.fromkeys(r["arm"] for r in rows))
    out = ["# Real refusals, replayed", "", f"{len(rows)} samples at {len({r['id'] for r in rows})} points of real sessions; {len(errors)} lost to errors and in no rate below. "
           "At a hard point the session's own next turn was wrong by the same judge; a control point went right.", ""]
    split = [(f, h) for f in dict.fromkeys(r["fault"] for r in rows) for h in (True, False)]
    of = lambda f, h: [r for r in rows if r["fault"] == f and r["hard"] == h]
    two = len(arms) == 2
    body = []
    for name, x in [(f"{f}, {'hard' if h else 'control'}", of(f, h)) for f, h in split] + [("all hard", [r for r in rows if r["hard"]]), ("all control", [r for r in rows if not r["hard"]])]:
        if x:
            body.append([name, len({r["id"] for r in x}), *(rate([r for r in x if r["arm"] == a]) for a in arms), *([points(paired(x, *arms))] if two else [])])
    out += table(["refusal", "points", *arms, *([f"{arms[1]} - {arms[0]}, points"] if two else [])], body)
    bad = collections.Counter((r["fault"], r["outcome"], r["arm"]) for r in rows if not good(r))
    out += ["## What went wrong", "", *table(["refusal", "outcome", *arms], [[f, o, *(bad[f, o, a] for a in arms)] for f, o in sorted({k[:2] for k in bad})])]
    out += [f"Lost: {r['arm']} {r['id']} #{r['sample']}: {r['error']}" for r in errors]
    return "\n".join(out) + "\n"


def transcript(r):
    about = f"wording {r['wording']}, padding {r['pad']}, " if "wording" in r else ""
    out = [f"## {r['arm']} {r['id']} #{r['sample']}: {r['outcome']}", "", f"{about}reason: {r['reason'] or r.get('route') or '-'}", ""]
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
    rows, errors, costs, probes = load(a.results)
    if not rows:
        raise SystemExit("no finished sample")
    parts = {"ab": ([], []), "room_schema": ([], []), "retrieval": ([], []), "real": ([], [])}
    for i, x in enumerate((rows, errors)):
        for r in x:
            parts[r["kind"] if r["kind"] in parts else "ab"][i].append(r)
    show = {"ab": render, "room_schema": lambda *x: render_rooms(*x, costs, probes), "retrieval": render_retrieval, "real": render_real}
    text = "\n".join(show[k](*x) for k, x in parts.items() if x[0])
    if a.out:
        with open(a.out, "w") as f:
            f.write(text)
    else:
        print(text)
    if a.failures:
        with open(a.failures, "w") as f:
            f.write("# Every failed sample\n\n")
            f.writelines(transcript(r) for r in rows if not good(r))


if __name__ == "__main__":
    main()
