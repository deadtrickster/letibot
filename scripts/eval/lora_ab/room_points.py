#!/usr/bin/env python3
"""Real room calls, cut before the call. room_points.py --out DIR [--window 120000] [--server URL] [--per-verb 10]

A point is a `room` call the harness accepted, in a session whose own `room` tool has every verb and
param rooms.py knows. Its prefix is the request the model got then, uncut. drive_rooms.py --points
respells the tool and the earlier calls per shape. DIR holds private session text.
"""
import argparse
import collections
import concurrent.futures
import glob
import hashlib
import json
import os
import sqlite3
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import replay  # noqa: E402
import rooms  # noqa: E402
import state  # noqa: E402

PARAMS = {k for v in rooms.READS for k in sum(rooms.fields(v), [])} | {"verb"}


def fits(tools_json):
    """Whether this head's `room` tool can be cut into every shape."""
    for t in json.loads(tools_json):
        f = (json.loads(t) if isinstance(t, str) else t).get("function") or {}
        if f.get("name") == "room":
            props = f["parameters"]["properties"]
            return set(rooms.READS) <= set(props["verb"].get("enum") or []) and PARAMS <= set(props)
    return False


def scan(path, known, window):
    d, seen, heads, out = replay.store(path), set(), {}, []
    try:
        rows = d.execute(
            "select t.id, t.session_id, t.stable_prefix_id, r.seq, json_extract(r.item_json, '$.call_id'), json_extract(r.item_json, '$.outcome.outcome') "
            "from transcript t join transcript_item r on r.transcript_id = t.id where r.kind = 'tool_result' and json_extract(r.item_json, '$.name') = 'room' "
            "order by t.created_at, t.id, r.seq").fetchall()
    except sqlite3.OperationalError:
        return out
    for tid, sid, pid, seq, cid, how in rows:
        if sid not in known or (sid, cid) in seen:
            continue
        seen.add((sid, cid))
        if pid not in heads:
            tools, size = d.execute("select tools_json, length(system) + length(tools_json) from stable_prefix where id = ?", (pid,)).fetchone()
            heads[pid] = fits(tools), size
        turn = d.execute("select seq, item_json from transcript_item where transcript_id = ? and kind = 'assistant' and seq < ? and instr(item_json, ?) > 0 "
                         "order by seq desc limit 1", (tid, seq, cid)).fetchone()
        calls = json.loads(turn[1])["tool_calls"] if turn else []
        mine = [c for c in calls if c["name"] == "room"]
        call = next((c for c in calls if c["id"] == cid), None)
        verb, args = rooms.parse("room", state.arguments(call["arguments"])) if call else (None, {})
        used = d.execute("select sum(length(item_json)) from transcript_item where transcript_id = ? and seq < ? and kind not in ('offer', 'segment_mark')", (tid, seq)).fetchone()[0] or 0
        p = {"store": path, "session": sid, "transcript": tid, "prefix": pid, "family": replay.family(known[sid][0]), "verb": verb or "none", "args": args,
             "tokens": (used + heads[pid][1]) // 4, "why_not": None}
        if not turn or not call:
            p["why_not"] = "its turn is not stored"
        elif not heads[pid][0]:
            p["why_not"] = "an older room tool"
        elif how != "ok" or verb not in rooms.READS:
            p["why_not"] = "the harness refused it"
        elif call is not mine[0]:
            p["why_not"] = "not the first room call of its turn"
        elif rooms.judge_real(p, [rooms.spell("verbs", verb, args)])[0] != "correct":
            p["why_not"] = "a call the other shapes forbid"
        elif p["tokens"] > window:
            p["why_not"] = "longer than the window"
        # The turn's own thinking comes before it and belongs to the answer.
        p["end"] = d.execute("select coalesce(max(seq), -1) from transcript_item where transcript_id = ? and seq < ? and kind not in ('offer', 'segment_mark', 'reasoning')",
                             (tid, turn[0])).fetchone()[0] if turn else -1
        out.append(p)
    return out


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--out", required=True)
    a.add_argument("--window", type=int, default=120000)
    a.add_argument("--server", help="a llama-server that counts the kept prefixes; it gets them")
    a.add_argument("--per-verb", type=int, default=10)
    a.add_argument("--jobs", type=int, default=8)
    a = a.parse_args()
    known, found = replay.sessions(), []
    stores = sorted(glob.glob(replay.BASE + "projects/*.db"), key=os.path.getsize, reverse=True)
    with concurrent.futures.ProcessPoolExecutor(a.jobs) as pool:
        for part in pool.map(scan, stores, [known] * len(stores), [a.window] * len(stores)):
            found += part
    use = [p for p in found if not p["why_not"]]
    use.sort(key=lambda p: hashlib.sha256(f"{p['session']}/{p['end']}".encode()).hexdigest())
    kept, verbs, one = [], collections.Counter(), collections.Counter()
    for p in use:
        if verbs[p["verb"]] >= a.per_verb or one[p["session"], p["verb"]] >= 2:
            continue
        n = replay.tokens(a.server, p) if a.server else p["tokens"]
        if isinstance(n, str) or n > a.window:
            continue
        p["tokens"] = n
        verbs[p["verb"]] += 1
        one[p["session"], p["verb"]] += 1
        p["messages"], p["tools"] = replay.prefix(p)
        p["id"] = "roomcall-" + hashlib.sha256(f"{p['session']}/{p['end']}".encode()).hexdigest()[:10]
        kept.append(p)
    count = lambda x, k: collections.Counter(p[k] for p in x)
    u, f = count(use, "verb"), count(found, "verb")
    text = replay.table([[v, n, u[v], verbs[v]] for v, n in f.most_common()], ["verb", "found", "usable", "kept"])
    text += "\n\n" + replay.table([[w, n] for w, n in count([p for p in found if p["why_not"]], "why_not").most_common()], ["not usable", "calls"])
    text += "\n\n" + replay.table([[w, n] for w, n in count(kept, "family").most_common()], ["source model", "kept"]) + f"\n\n{len(found)} found, {len(use)} usable, {len(kept)} kept"
    print(text)
    os.makedirs(a.out, exist_ok=True)
    with open(os.path.join(a.out, "room-counts.txt"), "w") as out:
        out.write(text + "\n")
    with open(os.path.join(a.out, "room-points.jsonl"), "w") as out:
        os.chmod(out.name, 0o600)
        out.writelines(json.dumps(p, ensure_ascii=False) + "\n" for p in kept)


if __name__ == "__main__":
    main()
