#!/usr/bin/env python3
"""Append to a window's gate.jsonl, the file the window dashboard's gate panel reads.

    gate.py FILE start --budget-h 4             the header: {ts, window_start, budget_h}
    gate.py FILE ITEM green|red|pending [--value V] [--note TEXT]
"""
import argparse
import json
import sys
import time

STATES = ("green", "red", "pending")


def line(path, obj):
    with open(path, "a") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("file")
    ap.add_argument("item")
    ap.add_argument("state", nargs="?")
    ap.add_argument("--value")
    ap.add_argument("--note", default="")
    ap.add_argument("--budget-h", type=float)
    a = ap.parse_args(argv)
    now = time.time()
    if a.item == "start":
        if a.budget_h is None:
            ap.error("start needs --budget-h")
        line(a.file, {"ts": now, "window_start": now, "budget_h": a.budget_h})
        return 0
    if a.state not in STATES:
        ap.error(f"state is one of {', '.join(STATES)}")
    value = a.value
    try:
        value = json.loads(a.value) if a.value is not None else None
    except ValueError:
        pass
    line(a.file, {"ts": now, "item": a.item, "state": a.state, "value": value, "note": a.note})
    return 0


if __name__ == "__main__":
    sys.exit(main())
