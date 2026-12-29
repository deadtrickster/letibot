#!/usr/bin/env python3
"""Judge the samples of drive_replay.py again after a change of the simulator or the judge. No model is asked.

    rescore_replay.py --points DIR/points.jsonl [--points ...] --results IN.jsonl --out OUT.jsonl
    rescore_replay.py --points IN.jsonl --relabel OUT.jsonl

With --relabel the points themselves get the session's outcome by the judge as it is now.
Every stored model turn is played again. A sample whose replies come out the same keeps its turns and gets the
new verdict; one that was shown another reply than it would get now is left out, so a re-run of the driver takes it again.
"""
import argparse
import collections
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import drive_replay  # noqa: E402
import replay  # noqa: E402
import state  # noqa: E402


class Changed(Exception):
    pass


def again(p, r):
    """The row with its new verdict, or None when the model saw a reply it would not get now."""
    said = [m for m in r["transcript"] if m["role"] == "assistant"]
    replies = {m["tool_call_id"]: m["content"] for m in r["transcript"] if m["role"] == "tool"}

    def ask(messages, n):
        for m in messages[len(p["messages"]):]:
            if m["role"] == "tool" and replies.get(m["tool_call_id"]) != m["content"]:
                raise Changed
        if n >= len(said):
            raise Changed  # it would have gone on
        m = said[n]
        calls = [(c["id"], c["function"]["name"], state.arguments(c["function"]["arguments"])) for c in m.get("tool_calls") or []]
        return m, calls, r["reason"] == "hits the token cap", {}
    try:
        verdict, detail, done, stop, new, _ = drive_replay.play(p, ask)
    except Changed:
        return None
    return {**r, "real": p["real"], "real_detail": p["real_detail"], "first": verdict, "reason": detail, "stop": stop, "turns": sum(m["role"] == "assistant" for m in new), "transcript": new,
            "outcome": replay.outcome(verdict, done, stop == "state unknown")}


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--points", action="append", required=True)
    a.add_argument("--results")
    a.add_argument("--out")
    a.add_argument("--relabel")
    a = a.parse_args()
    points = {}
    for path in a.points:
        with open(path) as f:
            points.update((p["id"], p) for p in map(json.loads, f))
    count = collections.Counter()
    if a.relabel:
        with open(a.relabel, "w") as out:
            os.chmod(a.relabel, 0o600)
            for p in points.values():
                was = p["real"]
                count[p["kind"], f"{was} -> {replay.grade(p)['real']}"] += 1
                out.write(json.dumps(p, ensure_ascii=False) + "\n")
        for k, n in sorted(count.items()):
            print(n, *k)
        return
    with open(a.results) as f, open(a.out, "w") as out:
        for r in map(json.loads, f):
            if "outcome" not in r:
                continue
            new = again(points[r["id"]], r)
            count[r["arm"], "taken again" if new is None else f"{r['outcome']} -> {new['outcome']}"] += 1
            if new:
                out.write(json.dumps(new, ensure_ascii=False) + "\n")
    for k, n in sorted(count.items()):
        print(n, *k)


if __name__ == "__main__":
    main()
