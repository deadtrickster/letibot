#!/usr/bin/env python3
"""Reduce the per-run counts into one results document.

Reads every `runs/*/counts.json` under the fixture root, groups by engine, and writes
`results.json` plus a markdown table on stdout: the numbers the acceptance is judged on -
room calls before the first outgoing message, whether the message reached the owner seat,
and the refusals seen - with the individual runs kept so a red number is traceable.

Two "before" columns, because they part company as soon as a send is refused: the first call
that TRIED to speak, and the first that landed.
"""

import argparse
import glob
import json
import os
import statistics
import sys

# A leticode session's ledger row is the engine the harness calls `darwin`: the reducer names the
# SHAPE of the evidence, the harness names the door the seat answered on, and the table groups by
# the door.
ENGINE_ALIAS = {"leticode": "darwin"}


def engine_of(row):
    return ENGINE_ALIAS.get(str(row.get("engine")), str(row.get("engine")))


def load(root):
    runs = []
    for path in sorted(glob.glob(os.path.join(root, "runs", "*", "counts.json"))):
        try:
            with open(path, encoding="utf-8") as handle:
                row = json.load(handle)
        except (OSError, json.JSONDecodeError) as exc:
            runs.append({"run": os.path.basename(os.path.dirname(path)), "error": str(exc)})
            continue
        row["counts_file"] = os.path.relpath(path, root)
        runs.append(row)
    return runs


def spread(rows, key):
    """Median, mean and the range of one per-run number, over the runs that have it."""
    vals = [r[key] for r in rows if r.get(key) is not None]
    if not vals:
        return {"median": None, "mean": None, "min": None, "max": None, "count": 0}
    return {
        "median": statistics.median(vals),
        "mean": round(statistics.mean(vals), 2),
        "min": min(vals),
        "max": max(vals),
        "count": len(vals),
    }


def summarise(rows):
    """One engine's shape: the calls before the message, the reach, the refusals."""
    return {
        "runs": len(rows),
        "reached_first_message": sum(1 for r in rows if r.get("first_message_call")),
        "reached_first_send": sum(1 for r in rows if r.get("first_sent_call")),
        "calls_before_first_message": spread(rows, "room_calls_before_first_message"),
        "calls_before_first_sent": spread(rows, "room_calls_before_first_sent"),
        "reached_owner": sum(1 for r in rows if r.get("reached_owner")),
        "refusals_total": sum(int(r.get("refusals") or 0) for r in rows),
        "call_errors_total": sum(int(r.get("call_errors") or 0) for r in rows),
        "woke_nobody_total": sum(int(r.get("woke_nobody") or 0) for r in rows),
        "room_calls": spread(rows, "room_calls_total"),
        "first_message_calls": sorted(
            {str(r.get("first_message_call")) for r in rows if r.get("first_message_call")}
        ),
        "first_sent_calls": sorted(
            {str(r.get("first_sent_call")) for r in rows if r.get("first_sent_call")}
        ),
        "refusal_notes": sorted({n for r in rows for n in (r.get("refusal_notes") or [])}),
        "errors": sorted({str(r.get("error")) for r in rows if r.get("error")}),
    }


def fmt(span):
    if span["median"] is None:
        return "none"
    return f"{span['median']} / {span['mean']} / {span['min']}-{span['max']}"


def table(mode, engines, runs):
    lines = [
        f"mode `{mode}`",
        "",
        "| engine | runs | tried to speak after (med/mean/min-max) |"
        " landed after (med/mean/min-max) | reached owner | refusals | call errors | first landed |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for engine in engines:
        s = summarise([r for r in runs if engine_of(r) == engine])
        lines.append(
            f"| {engine} | {s['runs']} | {fmt(s['calls_before_first_message'])} |"
            f" {fmt(s['calls_before_first_sent'])} |"
            f" {s['reached_owner']}/{s['runs']} | {s['refusals_total']} |"
            f" {s['call_errors_total']} | {', '.join(s['first_sent_calls']) or 'nothing landed'} |"
        )
    return "\n".join(lines)


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", required=True)
    ap.add_argument("--mode", default="before")
    ap.add_argument("--bin", default="")
    ap.add_argument("--engines", default="claude,darwin")
    ap.add_argument("--runs", type=int, default=0)
    ap.add_argument("--prompt", default="")
    args = ap.parse_args(argv)

    rows = load(args.root)
    engines = [e for e in args.engines.split(",") if e]
    out = {
        "mode": args.mode,
        "bin": args.bin,
        "runs_per_engine": args.runs,
        "prompt": args.prompt,
        "target": {
            "calls_before_first_message": 1,
            "calls_before_first_sent": 1,
            "outgoing_messages": 1,
            "reached_owner": True,
            "refusals": 0,
        },
        "summary": {e: summarise([r for r in rows if engine_of(r) == e]) for e in engines},
        "runs": rows,
    }
    path = os.path.join(args.root, "results.json")
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(out, handle, ensure_ascii=False, indent=2, sort_keys=True)
        handle.write("\n")
    print(table(args.mode, engines, rows))
    print(f"\nwritten: {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
