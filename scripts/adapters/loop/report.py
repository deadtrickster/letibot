#!/usr/bin/env python3
"""Per-category solve picture of measured items: complete, always, never, in band, and fail reasons.

    report.py ITEMS SAMPLES [--n 8]
"""
import argparse
import collections
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import letichat_ground  # noqa: E402


def load(items_path, samples_path):
    with open(items_path) as f:
        items = {letichat_ground.tid("ground", it["text"]): it for it in map(json.loads, f)}
    got = collections.defaultdict(dict)
    why = collections.defaultdict(collections.Counter)
    with open(samples_path) as f:
        for r in map(json.loads, f):
            if "error" in r or r["task_id"] not in items:
                continue
            got[r["task_id"]][r["k"]] = r["passed"]
            if not r["passed"]:
                why[items[r["task_id"]]["cat"]][(r["why"] or "language").split(",")[0][:40]] += 1
    return items, got, why


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("items")
    ap.add_argument("samples")
    a = ap.parse_args()
    items, got, why = load(a.items, a.samples)
    table = collections.defaultdict(collections.Counter)
    for tid, ks in got.items():
        cat = items[tid]["cat"]
        n, s = len(ks), sum(ks.values())
        state = "always" if s == n else "never" if s == 0 else "mixed"
        table[cat][f"{state}@{n}"] += 1
    for cat in sorted(table):
        print(cat, dict(sorted(table[cat].items())), dict(why[cat].most_common(3)))


if __name__ == "__main__":
    main()
