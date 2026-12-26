#!/usr/bin/env python3
"""Held-out split of the tool-use set, stratified by pattern (tool and kind).

    split_heldout.py DATASET.jsonl [--frac 0.10] [--salt tooluse-1228]

Writes DATASET.train.jsonl, DATASET.heldout.jsonl and DATASET.split.json (sha256 of all three,
counts per stratum, the held-out ids). Rows that share a bad call and reply are one group and land
on one side, so a near-copy cannot leak the answer. Order within a stratum is sha256(salt, group),
so the split is the same on every run. Each stratum gets round(frac x n) rows by largest
remainder, so the total is round(frac x N); a stratum of one row stays in train, and a group larger
than what its stratum has left is skipped, so a stratum made of a few big groups can hold out fewer.
"""
import argparse
import collections
import hashlib
import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from tooluse_format import CUT, ELIDED, kind  # noqa: E402


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def group_key(row):
    b = row["bad_action"]
    return json.dumps([b.get("tool"), b.get("args"), row.get("tool_reply")], sort_keys=True, ensure_ascii=False)


def cut_target(row):
    s = json.dumps(row["corrected_action"], ensure_ascii=False)
    return CUT in s or ELIDED in s


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("dataset")
    ap.add_argument("--frac", type=float, default=0.10)
    ap.add_argument("--salt", default="tooluse-1228")
    a = ap.parse_args(argv)
    lines = open(a.dataset, encoding="utf-8").read().splitlines()
    rows = [json.loads(x) for x in lines]
    strata = collections.defaultdict(lambda: collections.defaultdict(list))
    for i, r in enumerate(rows):
        strata[kind(r)][group_key(r)].append(i)
    n_total = len(rows)
    want_total = round(a.frac * n_total)
    quota = {}
    for k, groups in strata.items():
        n = sum(len(g) for g in groups.values())
        quota[k] = a.frac * n if n > 1 else 0.0
    alloc = {k: math.floor(q) for k, q in quota.items()}
    rest = want_total - sum(alloc.values())
    for k in sorted(quota, key=lambda k: (-(quota[k] - alloc[k]), k))[:max(0, rest)]:
        alloc[k] += 1
    held = set()
    for k, groups in strata.items():
        order = sorted(groups, key=lambda g: hashlib.sha256((a.salt + "\0" + g).encode()).hexdigest())
        took = 0
        for g in order:
            if took >= alloc[k]:
                break
            if took + len(groups[g]) > alloc[k]:
                continue
            held.update(groups[g])
            took += len(groups[g])
    base = a.dataset[: -len(".jsonl")] if a.dataset.endswith(".jsonl") else a.dataset
    paths = {"train": base + ".train.jsonl", "heldout": base + ".heldout.jsonl"}
    with open(paths["train"], "w", encoding="utf-8") as tr, open(paths["heldout"], "w", encoding="utf-8") as ho:
        for i, line in enumerate(lines):
            (ho if i in held else tr).write(line + "\n")
    per = {}
    for k, groups in sorted(strata.items()):
        idx = [i for g in groups.values() for i in g]
        per[k] = {"rows": len(idx), "groups": len(groups), "heldout": sum(i in held for i in idx),
                  "train": sum(i not in held for i in idx)}
    by_tool = collections.Counter()
    by_tool_held = collections.Counter()
    for i, r in enumerate(rows):
        t = r["corrected_action"].get("tool", "none")
        by_tool[t] += 1
        by_tool_held[t] += i in held
    manifest = {
        "source": os.path.abspath(a.dataset), "source_sha256": sha256(a.dataset), "source_rows": n_total,
        "method": f"stratified by pattern, groups by (bad call, reply), order sha256(salt+group), "
                  f"largest remainder, frac {a.frac}, salt {a.salt!r}",
        "train": {"path": paths["train"], "rows": n_total - len(held), "sha256": sha256(paths["train"]),
                  "cut_targets": sum(cut_target(r) for i, r in enumerate(rows) if i not in held)},
        "heldout": {"path": paths["heldout"], "rows": len(held), "sha256": sha256(paths["heldout"]),
                    "cut_targets": sum(cut_target(r) for i, r in enumerate(rows) if i in held)},
        "strata": per,
        "by_target_tool": {t: {"rows": by_tool[t], "heldout": by_tool_held[t]} for t in sorted(by_tool)},
        "heldout_ids": sorted(rows[i]["id"] for i in held),
    }
    with open(base + ".split.json", "w") as f:
        json.dump(manifest, f, indent=1)
    print(f"train {manifest['train']['rows']}  heldout {manifest['heldout']['rows']}  strata {len(per)} "
          f"(held-out in {sum(1 for v in per.values() if v['heldout'])})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
