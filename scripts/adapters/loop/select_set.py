#!/usr/bin/env python3
"""Build the training set from measured rounds: grounding items solved 1-7 of 8 by base qwen4, plus
the kept ids of the first solve-rate filter.

    select_set.py --rounds DIR... --base SUMMARY --set-out JSONL --keep-out JSON

--set-out is data/ground-set.jsonl (read by letichat_ground.set_tasks). --keep-out has the
summary.json shape the window script ships as keep.json: kept_ids, plus counts and a histogram.
"""
import argparse
import collections
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import letichat  # noqa: E402
import letichat_ground  # noqa: E402
import prep  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rounds", nargs="+", required=True, help="round dirs holding round.jsonl and m-round/")
    ap.add_argument("--base", required=True)
    ap.add_argument("--set-out", required=True)
    ap.add_argument("--keep-out", required=True)
    ap.add_argument("--n", type=int, default=8)
    ap.add_argument("--exclude", help="text substrings, one per line, of items dropped on review")
    ap.add_argument("--drop-cats", default="T-clock,T2-midnight,T2-age,B2", help="categories with ambiguous labels")
    a = ap.parse_args()
    items, got = {}, collections.defaultdict(dict)
    for d in a.rounds:
        with open(os.path.join(d, "round.jsonl")) as f:
            for it in map(json.loads, f):
                items.setdefault(letichat_ground.tid("ground", it["text"]), it)
        path = os.path.join(d, "m-round", "samples.jsonl")
        if os.path.exists(path):
            with open(path) as f:
                for r in map(json.loads, f):
                    if "error" not in r:
                        got[r["task_id"]][r["k"]] = r["passed"]
    excl = []
    if a.exclude:
        with open(a.exclude) as f:
            excl = [x.strip() for x in f if x.strip() and not x.startswith("#")]
    hist, chosen = collections.Counter(), []
    for tid, it in items.items():
        ks = got.get(tid, {})
        if len(ks) < a.n:
            continue
        s = sum(v for k, v in ks.items() if k < a.n)
        hist[s] += 1
        if not 0 < s < a.n:
            continue
        if it["cat"] in a.drop_cats.split(",") or it["need"] == ["web_search"] and prep.FAMILY.search(it["text"]):
            continue
        if any(x in it["text"] for x in excl):
            continue
        if it["cat"] == "S" and not any(ch.isdigit() for v in it["answer_any"] for ch in v):
            continue  # a named answer has spelling and transliteration variants the label misses
        chosen.append((tid, s, it))
    with open(a.set_out, "w") as f:
        for _, s, it in chosen:
            f.write(json.dumps({**it, "solved": s, "of": a.n}, ensure_ascii=False) + "\n")
    with open(a.base) as f:
        base = json.load(f)
    train, held = letichat.split([{"id": t} for t, _, _ in chosen] + [{"id": t} for t in base["kept_ids"]])
    held_ids = {t["id"] for t in held}
    ids = base["kept_ids"] + [t for t, _, _ in chosen]
    old_kinds = collections.Counter(t.split("-")[0] for t in base["kept_ids"])
    cats = collections.Counter(it["cat"] for _, _, it in chosen)
    langs = collections.Counter(it["lang"] for _, _, it in chosen)
    need = collections.Counter("source" if it["need"] else "direct" for _, _, it in chosen)
    ground = old_kinds.get("ground", 0) + len(chosen)
    band = collections.Counter(s for _, s, _ in chosen)
    full = band + collections.Counter(base["solved"][t] for t in base["kept_ids"])
    out = {"n": a.n, "kept": len(ids), "kept_ids": ids, "train": len(ids) - len(held_ids & set(ids)),
           "heldout": len(held_ids & set(ids)), "ground": ground, "ground_share": round(ground / len(ids), 3),
           "base_kinds": old_kinds, "new_cats": cats, "new_langs": langs, "new_need": need,
           "new_band_hist": dict(sorted(band.items())),
           "set_band_hist": dict(sorted(full.items())), "measured_hist": dict(sorted(hist.items())),
           "base_summary": os.path.abspath(a.base)}
    with open(a.keep_out, "w") as f:
        json.dump(out, f, indent=1, ensure_ascii=False)
    print(json.dumps({k: v for k, v in out.items() if k != "kept_ids"}, ensure_ascii=False))


if __name__ == "__main__":
    main()
