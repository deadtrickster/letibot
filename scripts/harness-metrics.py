#!/usr/bin/env python3
"""The "wandering" metrics over a letibot store, as a JSON snapshot.

    scripts/harness-metrics.py [--store DIR] [--window 30d|all|SINCE..UNTIL]... [--until MS] [-o FILE]

Reads metrics.db, shared.db and projects/*.db read-only (sqlite mode=ro). Never reads
message text: names, outcomes and counts come out of SQL `json_extract`, `read`
arguments are hashed on arrival and `bash` arguments are reduced to a commit flag in SQL.
Ids in the output are sha256-truncated.
"""
import argparse
import bisect
import collections
import datetime
import glob
import hashlib
import json
import os
import sqlite3
import sys
import time

DAY_MS = 86_400_000
WORK_DOORS = ("prompt", "message")
EDIT_TOOLS = ("edit", "write")
PER_TOOL_MIN_CALLS = 10
FAMILIES = (
    ("qwen4", ("qwen4",)),
    ("darwin", ("darwin",)),
    ("deepseek41", ("deepseek41/",)),
    ("mia", ("mia/",)),
    ("kimi", ("kimi",)),
    ("glm", ("glm",)),
    ("deepseek", ("deepseek",)),
    ("qwen3.8", ("qwen-3.8", "qwen3.8")),
)
# A commit is a `bash` call whose arguments name `git commit` (with or without `-C dir`).
COMMIT_SQL = (
    "(instr(a, 'git commit') > 0 OR a LIKE '%git -C %commit%' "
    "OR a LIKE '%git -c %commit%')"
)


def family(model):
    m = (model or "").lower()
    for fam, needles in FAMILIES:
        if any(n in m for n in needles):
            return fam
    return "other" if m else "unknown"


def hid(s):
    return hashlib.sha256(str(s).encode()).hexdigest()[:16]


def ro(path):
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def num(x):
    try:
        return int(x)
    except (TypeError, ValueError):
        return 0


def parse_window(spec, until_ms):
    """`30d` = the 30 days before `until_ms`, `all`, or `SINCE..UNTIL` as ISO dates."""
    if spec == "all":
        return spec, 0, until_ms
    if spec.endswith("d") and spec[:-1].isdigit():
        return spec, until_ms - int(spec[:-1]) * DAY_MS, until_ms
    lo, _, hi = spec.partition("..")

    def ms(d):
        dt = datetime.datetime.fromisoformat(d)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=datetime.timezone.utc)
        return int(dt.timestamp() * 1000)

    return spec, ms(lo), ms(hi) if hi else until_ms


class Turn:
    __slots__ = (
        "turn_id", "session_id", "transcript_id", "ts", "model", "family", "door",
        "role", "outcome", "rounds", "tool_calls", "tool_errors", "out_tokens",
        "calls", "failed", "outcomes", "adj_fail_pairs", "edits_ok", "tx",
        "commits_ok", "last_commit_seq", "last_edit_seq", "reads", "reread_extra",
        "reread_max", "paths", "path_reread_extra", "path_reread_max", "claims",
    )

    def __init__(self, **kw):
        for k in self.__slots__:
            setattr(self, k, kw.get(k))
        self.calls = collections.Counter()
        self.failed = collections.Counter()
        self.outcomes = collections.Counter()
        self.claims = collections.Counter()
        self.adj_fail_pairs = 0
        self.edits_ok = 0
        self.tx = False
        self.commits_ok = 0
        self.last_commit_seq = -1
        self.last_edit_seq = -1
        self.reads = collections.Counter()
        self.reread_extra = 0
        self.reread_max = 0
        self.paths = collections.Counter()
        self.path_reread_extra = 0
        self.path_reread_max = 0

    @property
    def solved(self):
        """Proxy until verifiers exist: a clean end with a commit in the turn."""
        return self.outcome == "eos" and self.commits_ok > 0

    @property
    def uncommitted_edit(self):
        return self.edits_ok > 0 and self.last_commit_seq < self.last_edit_seq


def load_sessions(store):
    out = {}
    with ro(os.path.join(store, "shared.db")) as s:
        for sid, model, role in s.execute("SELECT id, model_id, role FROM session"):
            out[sid] = (model or "", role or "unrecorded")
    return out


def load_turns(store, sessions, since, until):
    """turn.end rows in [since, until), with their tool.call events and claims."""
    turns = {}
    anon = 0
    with ro(os.path.join(store, "metrics.db")) as m:
        q = (
            "SELECT turn_id, session_id, transcript_id, ts_ms, name, outcome, n3,"
            " json_extract(attrs,'$.door'), json_extract(attrs,'$.rounds'),"
            " json_extract(attrs,'$.tool_calls'), json_extract(attrs,'$.tool_errors')"
            " FROM event WHERE kind='turn.end' AND ts_ms >= ? AND ts_ms < ?"
        )
        for tid, sid, xid, ts, model, outc, n3, door, rounds, tc, te in m.execute(q, (since, until)):
            smodel, role = sessions.get(sid, ("", "unrecorded"))
            model = model or smodel
            if tid is None:
                anon += 1
                tid = f"anon:{anon}"
            turns[tid] = Turn(
                turn_id=tid, session_id=sid, transcript_id=xid, ts=ts, model=model,
                family=family(model), door=door or "unknown", role=role,
                outcome=outc or "unknown", rounds=num(rounds), tool_calls=num(tc),
                tool_errors=num(te), out_tokens=num(n3),
            )
        # A turn's calls are timestamped before its end, so look back a day for long turns.
        q = (
            "SELECT turn_id, name, outcome, json_extract(attrs,'$.edit') FROM event"
            " WHERE kind='tool.call' AND ts_ms >= ? AND ts_ms < ? AND turn_id IS NOT NULL"
            " ORDER BY turn_id, id"
        )
        prev = None
        orphans = 0
        for tid, name, outc, edit in m.execute(q, (max(0, since - DAY_MS), until)):
            t = turns.get(tid)
            if t is None:
                orphans += 1
                prev = None
                continue
            name = name or "?"
            t.calls[name] += 1
            t.outcomes[outc or "?"] += 1
            bad = outc == "failed"
            if bad:
                t.failed[name] += 1
                if prev is not None and prev[0] == tid and prev[1] == name and prev[2]:
                    t.adj_fail_pairs += 1
            if num(edit) and outc == "ok":
                t.edits_ok += 1
            prev = (tid, name, bad)
        q = "SELECT turn_id, outcome FROM event WHERE kind='context.claim' AND ts_ms >= ? AND ts_ms < ?"
        for tid, outc in m.execute(q, (max(0, since - DAY_MS), until)):
            if tid in turns:
                turns[tid].claims[outc or "?"] += 1
        starts = collections.defaultdict(list)
        q = (
            "SELECT transcript_id, ts_ms, turn_id FROM event WHERE kind='turn.start'"
            " AND ts_ms >= ? AND ts_ms < ? AND transcript_id IS NOT NULL AND turn_id IS NOT NULL"
        )
        for xid, ts, tid in m.execute(q, (max(0, since - DAY_MS), until)):
            if tid in turns:
                starts[xid].append((ts, tid))
        compactions = collections.defaultdict(collections.Counter)
        q = "SELECT session_id, outcome FROM event WHERE kind='compaction' AND ts_ms >= ? AND ts_ms < ?"
        for sid, outc in m.execute(q, (since, until)):
            compactions[sid][outc or "?"] += 1
    for v in starts.values():
        v.sort()
    return turns, starts, compactions, orphans


def scan_transcripts(store, turns, starts, since, until):
    """Commits, edits and re-reads per turn, from the project dbs' tool calls."""
    stats = collections.Counter()
    session_tx = collections.defaultdict(lambda: {"edited": False, "committed": False})
    for path in sorted(glob.glob(os.path.join(store, "projects", "*.db"))):
        try:
            db = ro(path)
            have = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        except sqlite3.DatabaseError:
            stats["project_db_unreadable"] += 1
            continue
        if "transcript_item" not in have:
            db.close()
            continue
        stats["project_dbs"] += 1
        tx_session = dict(db.execute("SELECT id, session_id FROM transcript"))
        wanted = {x for x in tx_session if x in starts}
        if not wanted:
            db.close()
            continue
        lo = max(0, since - DAY_MS)
        calls = {}
        q = (
            "WITH c AS (SELECT t.transcript_id AS xid, t.seq AS seq, t.created_at AS at,"
            " json_extract(j.value,'$.id') AS cid, json_extract(j.value,'$.name') AS nm,"
            " json_extract(j.value,'$.arguments') AS a"
            " FROM transcript_item t, json_each(t.item_json,'$.tool_calls') j"
            " WHERE t.kind='assistant' AND t.created_at >= ? AND t.created_at < ?)"
            " SELECT xid, seq, at, cid, nm, CASE WHEN nm='read' THEN a END,"
            f" CASE WHEN nm='bash' THEN {COMMIT_SQL} ELSE 0 END FROM c ORDER BY xid, seq"
        )
        for xid, seq, at, cid, name, rargs, commit in db.execute(q, (lo, until)):
            if xid not in wanted:
                continue
            tid = turn_at(starts[xid], at)
            calls[(xid, cid)] = (tid, bool(commit))
            if name == "read" and tid is not None:
                full, path = read_keys(rargs)
                turns[tid].reads[full] += 1
                turns[tid].paths[path] += 1
                rargs = None
        q = (
            "SELECT transcript_id, seq, created_at, json_extract(item_json,'$.call_id'),"
            " json_extract(item_json,'$.name'), json_extract(item_json,'$.outcome.outcome'),"
            " (json_extract(item_json,'$.edits') IS NOT NULL OR json_extract(item_json,'$.edit') IS NOT NULL)"
            " FROM transcript_item WHERE kind='tool_result' AND created_at >= ? AND created_at < ?"
        )
        for xid, seq, at, cid, name, outc, has_edit in db.execute(q, (lo, until)):
            if xid not in wanted:
                continue
            tid, commit = calls.get((xid, cid), (turn_at(starts[xid], at), False))
            sid = tx_session[xid]
            ok = outc == "ok"
            edit = ok and (name in EDIT_TOOLS or bool(has_edit))
            if edit:
                session_tx[sid]["edited"] = True
            if commit and ok:
                session_tx[sid]["committed"] = True
            if tid is None:
                continue
            t = turns[tid]
            if edit:
                t.last_edit_seq = max(t.last_edit_seq, seq)
            if commit and ok:
                t.commits_ok += 1
                t.last_commit_seq = max(t.last_commit_seq, seq)
        for xid in wanted:
            _ = session_tx[tx_session[xid]]  # present, even with no edit or commit
            for _, tid in starts[xid]:
                turns[tid].tx = True
        stats["transcripts"] += len(wanted)
        db.close()
    for t in turns.values():
        if t.reads:
            t.reread_extra = sum(n - 1 for n in t.reads.values())
            t.reread_max = max(t.reads.values())
            t.path_reread_extra = sum(n - 1 for n in t.paths.values())
            t.path_reread_max = max(t.paths.values())
        t.reads = t.paths = None
    return stats, session_tx


def turn_at(starts, at):
    i = bisect.bisect_right(starts, (at, "\uffff")) - 1
    return starts[i][1] if i >= 0 else None


def read_keys(rargs):
    """Hashes of a read call's whole arguments and of its path alone."""
    try:
        a = json.loads(rargs) if isinstance(rargs, str) else rargs
        canon = json.dumps(a, sort_keys=True, separators=(",", ":"))
        path = a.get("path") if isinstance(a, dict) else None
    except (TypeError, ValueError):
        canon, path = str(rargs), None
    path = canon if path is None else str(path)
    return hashlib.sha256(canon.encode()).digest()[:12], hashlib.sha256(path.encode()).digest()[:12]


def rate(n, d):
    return round(n / d, 4) if d else None


def mean(xs):
    xs = list(xs)
    return round(sum(xs) / len(xs), 2) if xs else None


def pct(xs, p):
    xs = sorted(xs)
    if not xs:
        return None
    return xs[min(len(xs) - 1, int(p * (len(xs) - 1) + 0.5))]


def aggregate_turns(ts):
    n = len(ts)
    if not n:
        return {"turns": 0}
    outcomes = collections.Counter(t.outcome for t in ts)
    calls = collections.Counter()
    failed = collections.Counter()
    tool_outcomes = collections.Counter()
    claims = collections.Counter()
    for t in ts:
        calls.update(t.calls)
        failed.update(t.failed)
        tool_outcomes.update(t.outcomes)
        claims.update(t.claims)
    total_calls = sum(calls.values())
    walls = [t for t in ts if t.outcome == "wall"]
    tx = [t for t in ts if t.tx]
    solved = [t for t in ts if t.solved]
    worst = sorted((t for t in tx if t.reread_extra), key=lambda t: -t.reread_extra)[:10]
    return {
        "turns": n,
        "outcomes": dict(outcomes),
        "tool_calls_per_turn": mean(t.tool_calls for t in ts),
        "tool_calls_p50": pct([t.tool_calls for t in ts], 0.5),
        "tool_calls_p90": pct([t.tool_calls for t in ts], 0.9),
        "rounds_per_turn": mean(t.rounds for t in ts),
        "tool_errors_per_turn": mean(t.tool_errors for t in ts),
        "turns_zero_tool_errors": sum(t.tool_errors == 0 for t in ts),
        "turns_ge3_tool_errors": sum(t.tool_errors >= 3 for t in ts),
        "turns_ge3_tool_errors_rate": rate(sum(t.tool_errors >= 3 for t in ts), n),
        "tool_call_events": total_calls,
        "tool_outcomes": dict(tool_outcomes),
        "tool_failed_rate": rate(sum(failed.values()), total_calls),
        "per_tool": {
            k: {"calls": c, "failed": failed[k], "failed_rate": rate(failed[k], c)}
            for k, c in calls.most_common()
            if c >= PER_TOOL_MIN_CALLS
        },
        "adjacent_same_tool_failed_pairs": sum(t.adj_fail_pairs for t in ts),
        "turns_with_adjacent_failed_pair": sum(t.adj_fail_pairs > 0 for t in ts),
        "wall_turns": outcomes["wall"],
        "stalled_turns": outcomes["stalled"],
        "length_turns": outcomes["length"],
        "failed_turns": outcomes["failed"],
        "bad_end_rate": rate(n - outcomes["eos"], n),
        "wall_turns_with_edits": sum(t.edits_ok > 0 for t in walls),
        "wall_turns_with_uncommitted_edits": sum(t.tx and t.uncommitted_edit for t in walls),
        "wall_turns_with_transcript": sum(t.tx for t in walls),
        "output_tokens_per_turn": mean(t.out_tokens for t in ts),
        "solved_turns": len(solved),
        "output_tokens_per_solved_turn": mean(t.out_tokens for t in solved),
        "tool_calls_per_solved_turn": mean(t.tool_calls for t in solved),
        "turns_with_transcript": len(tx),
        "reread_extra_calls": sum(t.reread_extra for t in tx),
        "reread_extra_per_turn": mean(t.reread_extra for t in tx),
        "turns_with_reread": sum(t.reread_max >= 2 for t in tx),
        "turns_with_reread_loop": sum(t.reread_max >= 3 for t in tx),
        "reread_loop_rate": rate(sum(t.reread_max >= 3 for t in tx), len(tx)),
        "path_reread_extra_per_turn": mean(t.path_reread_extra for t in tx),
        "turns_with_path_read_ge5": sum(t.path_reread_max >= 5 for t in tx),
        "path_read_ge5_rate": rate(sum(t.path_reread_max >= 5 for t in tx), len(tx)),
        "worst_reread_turns": [
            {"turn": hid(t.turn_id), "extra": t.reread_extra, "max_same": t.reread_max, "max_same_path": t.path_reread_max}
            for t in worst
        ],
        "context_claims": dict(claims),
    }


def build_sessions(turns, compactions, session_tx):
    by = collections.defaultdict(list)
    for t in turns.values():
        if t.session_id:
            by[t.session_id].append(t)
    out = []
    for sid, ts in by.items():
        ts.sort(key=lambda t: t.ts)
        fams = collections.Counter(t.family for t in ts)
        tx = session_tx.get(sid)
        edited = any(t.edits_ok for t in ts) or bool(tx and tx["edited"])
        out.append({
            "family": fams.most_common(1)[0][0],
            "role": ts[-1].role,
            "door": "work" if any(t.door in WORK_DOORS for t in ts) else "background",
            "last_outcome": ts[-1].outcome,
            "compactions": sum(compactions.get(sid, {}).values()),
            "compactions_failed": compactions.get(sid, {}).get("failed", 0),
            "edited": edited,
            "has_transcript": tx is not None,
            "committed": bool(tx and tx["committed"]),
        })
    return out


def aggregate_sessions(ss):
    n = len(ss)
    if not n:
        return {"sessions": 0}
    edited = [s for s in ss if s["edited"] and s["has_transcript"]]
    return {
        "sessions": n,
        "last_turn_outcomes": dict(collections.Counter(s["last_outcome"] for s in ss)),
        "compactions": sum(s["compactions"] for s in ss),
        "compactions_failed": sum(s["compactions_failed"] for s in ss),
        "compactions_per_session": mean(s["compactions"] for s in ss),
        "sessions_with_compaction": sum(s["compactions"] > 0 for s in ss),
        "sessions_edited": len(edited),
        "sessions_edited_never_committed": sum(not s["committed"] for s in edited),
        "edited_never_committed_rate": rate(sum(not s["committed"] for s in edited), len(edited)),
    }


DIMENSIONS = {
    "all": (lambda t: "all", lambda s: "all"),
    "family": (lambda t: t.family, lambda s: s["family"]),
    "model": (lambda t: t.model or "unknown", None),
    "door": (lambda t: t.door, None),
    "role": (lambda t: t.role, lambda s: s["role"]),
    "family_work": (
        lambda t: t.family if t.door in WORK_DOORS else None,
        lambda s: s["family"] if s["door"] == "work" else None,
    ),
    "family_door": (lambda t: f"{t.family}|{t.door}", None),
    "family_role": (lambda t: f"{t.family}|{t.role}", lambda s: f"{s['family']}|{s['role']}"),
    "week_family": (
        lambda t: datetime.datetime.fromtimestamp(t.ts / 1000, datetime.timezone.utc).strftime("%G-W%V") + "|" + t.family,
        None,
    ),
}


def snapshot(store, since, until):
    t0 = time.time()
    sessions = load_sessions(store)
    turns, starts, compactions, orphans = load_turns(store, sessions, since, until)
    tx_stats, session_tx = scan_transcripts(store, turns, starts, since, until)
    sess = build_sessions(turns, compactions, session_tx)
    groups = {}
    for dim, (tkey, skey) in DIMENSIONS.items():
        tb = collections.defaultdict(list)
        for t in turns.values():
            k = tkey(t)
            if k is not None:
                tb[k].append(t)
        sb = collections.defaultdict(list)
        if skey:
            for s in sess:
                k = skey(s)
                if k is not None:
                    sb[k].append(s)
        groups[dim] = {}
        for k in sorted(set(tb) | set(sb)):
            g = aggregate_turns(tb.get(k, []))
            if skey:
                g["session"] = aggregate_sessions(sb.get(k, []))
            groups[dim][k] = g
    return {
        "since_ms": since,
        "until_ms": until,
        "since": iso(since),
        "until": iso(until),
        "coverage": {
            "turns": len(turns),
            "turns_with_transcript": sum(t.tx for t in turns.values()),
            "tool_calls_without_turn": orphans,
            **tx_stats,
        },
        "elapsed_s": round(time.time() - t0, 1),
        "groups": groups,
    }


def iso(ms):
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).isoformat(timespec="seconds")


DEFINITIONS = {
    "turn": "a metrics.db turn.end row; model = its name, else the session's model_id; door = attrs.door",
    "work doors": "prompt and message (family_work); wake/nag/etc. are background turns",
    "tool_failed_rate": "tool.call events with outcome failed / all tool.call events in the turn",
    "adjacent_same_tool_failed_pairs": "consecutive tool.call events in one turn (event id order), both failed, same tool",
    "solved turn": "proxy until verifiers exist: outcome eos and an ok `git commit` bash call in the turn",
    "commit": "a bash call whose arguments contain `git commit` or `git -C <dir> ... commit`, result ok",
    "reread": "read calls in one turn with identical arguments (hashed); extra = repeats beyond the first, loop = one call made >=3 times",
    "path reread": "read calls in one turn on the same path, any offset (hashed); ge5 = one path read >=5 times",
    "transcript turn": "transcript items are assigned to the last turn.start of their transcript at or before created_at",
    "wall_turns_with_uncommitted_edits": "wall turns with an ok edit after the turn's last ok commit (transcript seq)",
    "sessions_edited_never_committed": "sessions with an ok edit and no ok commit in the window (sessions with a transcript only)",
    "compactions_per_session": "metrics.db compaction events per session with turns in the window",
}


TABLE_FAMILIES = ("qwen4", "darwin", "deepseek41", "mia", "glm", "kimi", "deepseek")
COLUMNS = (
    ("turns", lambda g: g["turns"]),
    ("tools/turn", lambda g: g.get("tool_calls_per_turn")),
    ("rounds/turn", lambda g: g.get("rounds_per_turn")),
    ("tool err/turn", lambda g: g.get("tool_errors_per_turn")),
    (">=3 err turns", lambda g: _pc(g.get("turns_ge3_tool_errors_rate"))),
    ("tool failed", lambda g: _pc(g.get("tool_failed_rate"))),
    ("edit failed", lambda g: _pc(g.get("per_tool", {}).get("edit", {}).get("failed_rate"))),
    ("adj fail pairs/100 turns", lambda g: _per100(g.get("adjacent_same_tool_failed_pairs"), g["turns"])),
    ("bad end", lambda g: _pc(g.get("bad_end_rate"))),
    ("walls (uncommitted)", lambda g: f"{g.get('wall_turns', 0)} ({g.get('wall_turns_with_uncommitted_edits', 0)})"),
    ("out tok/turn", lambda g: _k(g.get("output_tokens_per_turn"))),
    ("out tok/solved", lambda g: _k(g.get("output_tokens_per_solved_turn"))),
    ("solved", lambda g: g.get("solved_turns")),
    ("same path >=5 reads", lambda g: _pc(g.get("path_read_ge5_rate"))),
    ("edited, no commit", lambda g: _pc(g.get("session", {}).get("edited_never_committed_rate"))),
    ("compactions/session", lambda g: g.get("session", {}).get("compactions_per_session")),
)


def _pc(x):
    return "-" if x is None else f"{100 * x:.1f}%"


def _k(x):
    return "-" if x is None else f"{x / 1000:.1f}k"


def _per100(n, d):
    return "-" if not d or n is None else f"{100 * n / d:.1f}"


def table(window, dim="family_work", families=TABLE_FAMILIES):
    """One markdown row per model family; columns as COLUMNS."""
    groups = window["groups"][dim]
    lines = [
        "| family | " + " | ".join(c for c, _ in COLUMNS) + " |",
        "|---|" + "---:|" * len(COLUMNS),
    ]
    for fam in families:
        g = groups.get(fam)
        if not g or not g.get("turns"):
            lines.append(f"| {fam} | " + " | ".join("-" if c != "turns" else "0" for c, _ in COLUMNS) + " |")
            continue
        lines.append(f"| {fam} | " + " | ".join(str("-" if f(g) is None else f(g)) for _, f in COLUMNS) + " |")
    return "\n".join(lines) + "\n"


def render(snap):
    out = []
    for name, w in snap["windows"].items():
        for dim, label in (("family_work", "work doors (prompt, message)"), ("family", "all doors")):
            out.append(f"### {name} ({w['since'][:10]} to {w['until'][:10]}), {label}\n\n{table(w, dim)}")
    return "\n".join(out)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--store", default=os.path.expanduser("~/.local/share/letibot"))
    ap.add_argument("--window", action="append", help="30d (default), all, or SINCE..UNTIL (ISO dates)")
    ap.add_argument("--until", type=int, help="window end, unix ms (default now)")
    ap.add_argument("-o", "--output", help="write JSON here (default stdout)")
    ap.add_argument("--md", help="also write the per-family tables as markdown")
    ap.add_argument("--from", dest="src", help="render --md from this snapshot instead of the store")
    a = ap.parse_args(argv)
    if a.src:
        with open(a.src) as f:
            snap = json.load(f)
        with open(a.md, "w") if a.md else sys.stdout as f:
            f.write(render(snap))
        return
    until = a.until or int(time.time() * 1000)
    out = {
        "tool": "harness-metrics",
        "version": 1,
        "generated_at": iso(int(time.time() * 1000)),
        "definitions": DEFINITIONS,
        "windows": {},
    }
    for spec in a.window or ["30d"]:
        name, since, hi = parse_window(spec, until)
        out["windows"][name] = snapshot(a.store, since, hi)
    text = json.dumps(out, indent=1, sort_keys=True)
    if a.output:
        with open(a.output, "w") as f:
            f.write(text + "\n")
    else:
        sys.stdout.write(text + "\n")
    if a.md:
        with open(a.md, "w") as f:
            f.write(render(out))


if __name__ == "__main__":
    main()
