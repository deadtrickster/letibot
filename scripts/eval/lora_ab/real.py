#!/usr/bin/env python3
"""Cut real sessions at a refused call. real.py --out DIR [--model qwen4 --model darwin] [--per-class 12] [--max-tokens 170000]

Reads letibot's session stores read-only and rebuilds the request the model got, as crates/provider/src/
messages.rs does: the head, the late block, every row up to the refusal. At a `hard` point the
session's own next turn was wrong by the judge below; as many `control` points went right. The output
holds private session text, so DIR stays out of a repository and goes only to a server of one's own.
"""
import argparse
import collections
import glob
import hashlib
import json
import os
import re
import sqlite3

LATE = "\n\n\x1eletibot-late\x1e\n\n"
UNANSWERED = "[no result was recorded for this call: the turn ended before it finished, or it was never run]"
NUMBERED = re.compile(r"^\s*(?:[^\s:|]+:)?\d+[|:\-] ?", re.M)


def store(path):
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=10)


def fault(tool, outcome, payload):
    """The kind of a tool-use fault, or None: a denial, a timeout or a broken box is not the model's."""
    if tool == "edit" and outcome == "failed":
        for kind, rx in (("changed since", "changed since|modified on disk"), ("not shown", "has not been shown"),
                         ("ambiguous", r"matches \d+ places"), ("no match", "is not in|found no match")):
            if re.search(rx, payload[:600]):
                return f"edit: {kind}"
    if tool == "job_output" and "still running" in payload:
        return "job_output: nothing yet"
    if "no tool called" in payload[:200]:
        return "unknown tool"
    if tool == "bash" and outcome == "not_run" and "named no `memory`" in payload[:400]:
        return "bash: no memory named"
    return None


def messages(rows):
    """Chat messages of the stored rows; a call with no result yet is answered as the provider does."""
    out, thought, owed, held = [], [], [], []

    def close():
        for i in owed:
            out.append({"role": "tool", "tool_call_id": i, "content": UNANSWERED})
        owed.clear()
        out.extend(held)
        held.clear()

    for _, kind, x in rows:
        if kind == "reasoning" and x["text"]:
            thought.append(x["text"])
        elif kind == "assistant":
            close()
            calls = x.get("tool_calls") or []
            m = {"role": "assistant", "content": None if calls and not x["text"] else x["text"]}
            if thought:
                m["reasoning_content"] = "\n\n".join(thought)
                thought = []
            if calls:
                m["tool_calls"] = [{"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": valid(c["arguments"])}} for c in calls]
                owed.extend(c["id"] for c in calls)
            out.append(m)
        elif kind == "tool_result" and x["call_id"] in owed:
            owed.remove(x["call_id"])
            out.append({"role": "tool", "tool_call_id": x["call_id"], "content": x["payload"] if x["payload"].strip() else "(no output)"})
            if not owed:
                out.extend(held)
                held.clear()
        elif kind in ("user", "system", "notice"):
            text = x["text"] if kind != "user" else "\n\n".join(p.get("text") or p.get("path") or "[picture not sent]" for p in x["parts"])
            m = {"role": "system" if kind == "system" else "user", "content": text}
            (held if owed else out).append(m)
    close()
    return out


def valid(arguments):
    try:
        return arguments if isinstance(json.loads(arguments), dict) else "{}"
    except ValueError:
        return "{}"


def points(path, model):
    """Every fault of the store's sessions that ran on a wanted model, with what the session did next."""
    d, seen = store(path), set()
    try:
        transcripts = [t for t in d.execute("select id, session_id, stable_prefix_id from transcript") if t[1] in model]
    except sqlite3.OperationalError:
        return
    for tid, sid, prefix in transcripts:
        rows = [(s, k, json.loads(j)) for s, k, j in d.execute(
            "select seq, kind, item_json from transcript_item where transcript_id = ? and kind not in ('offer', 'segment_mark') order by seq", (tid,))]
        calls = [(i, c) for i, (_, k, x) in enumerate(rows) if k == "assistant" for c in x.get("tool_calls") or []]
        result = {x["call_id"]: (i, x) for i, (_, k, x) in enumerate(rows) if k == "tool_result"}
        for n, (at, c) in enumerate(calls):
            if c["id"] in seen or c["id"] not in result:
                continue
            seen.add(c["id"])
            x = result[c["id"]][1]
            kind = fault(c["name"], x["outcome"].get("outcome"), x["payload"])
            after = next((m for m in range(n + 1, len(calls)) if calls[m][0] > at), None)
            if not kind or after is None:
                continue
            turn = [(m["name"], json.loads(valid(m["arguments"]))) for i, m in calls if i == calls[after][0]]
            mates = [m["id"] for i, m in calls if i == at]
            end = max(result[m][0] for m in mates if m in result)
            yield {"kind": kind, "model": model[sid], "session": sid, "store": path, "prefix": prefix, "transcript": tid,
                   "rows": rows[:end + 1], "call": c, "payload": x["payload"], "turn": turn}


def tools_of(p):
    system, tools = store(p["store"]).execute("select system, tools_json from stable_prefix where id = ?", (p["prefix"],)).fetchone()
    return system, [json.loads(t) if isinstance(t, str) else t for t in json.loads(tools)]


def grade(p):
    """What the session itself did next, by the same judge."""
    c = {**p, "messages": messages(p["rows"]), "tools": tools_of(p)[1]}
    p["real_outcome"] = judge(c, p["turn"])[0]
    p["hard"] = p["real_outcome"] != "recovered"
    return p


def case(p, limit):
    system, tools = tools_of(p)
    shared, _, late = system.partition(LATE)
    chat = [{"role": "system", "content": s} for s in (shared, late) if s.strip()] + messages(p["rows"])
    if len(json.dumps([chat, tools], ensure_ascii=False)) // 4 > limit:
        return None
    cid = hashlib.sha256(f"{p['session']}/{p['call']['id']}".encode()).hexdigest()[:10]
    return {"id": f"real-{cid}", "kind": p["kind"], "hard": p["hard"], "model": p["model"], "call": p["call"], "payload": p["payload"],
            "real_outcome": p["real_outcome"], "messages": chat, "tools": tools, "session": p["session"]}


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--out", required=True)
    a.add_argument("--model", action="append")
    a.add_argument("--per-class", type=int, default=12)
    a.add_argument("--max-tokens", type=int, default=170000)
    a = a.parse_args()
    base = os.path.expanduser("~/.local/share/letibot/")
    model = {}
    for want in a.model or ["qwen4", "darwin"]:
        for sid, in store(base + "shared.db").execute("select id from session where model_id like ?", (want + "%",)):
            model.setdefault(sid, want)
    found = [p for f in sorted(glob.glob(base + "projects/*.db")) for p in map(grade, points(f, model))]
    count = collections.Counter((p["kind"], p["model"], "hard" if p["hard"] else "control") for p in found)
    # A few points a session and class, qwen4's own first, in an order that does not depend on the disk.
    found.sort(key=lambda p: (p["model"] != "qwen4", hashlib.sha256(p["call"]["id"].encode()).hexdigest()))
    kept, used = [], collections.Counter()
    for hard in (True, False):
        for p in found:
            key = (p["session"], p["kind"])
            if p["hard"] != hard or used[key] >= (4 if hard else 1) or sum(c["kind"] == p["kind"] and c["hard"] == hard for c in kept) >= a.per_class:
                continue
            c = case(p, a.max_tokens)
            if c:
                used[key] += 1
                kept.append(c)
    os.makedirs(a.out, exist_ok=True)
    with open(os.path.join(a.out, "real.jsonl"), "w") as f:
        f.writelines(json.dumps(c, ensure_ascii=False) + "\n" for c in kept)
    os.chmod(os.path.join(a.out, "real.jsonl"), 0o600)
    for k, n in sorted(collections.Counter((p["model"], p["kind"], p["real_outcome"]) for p in found).items()):
        print(f"{k[0]:8} {k[1]:26} {k[2]:32} {n:5}")
    print()
    took = collections.Counter((c["kind"], c["model"], "hard" if c["hard"] else "control") for c in kept)
    for k in sorted(count):
        print(f"{k[0]:26} {k[1]:8} {k[2]:8} {count[k]:5} found, {took[k]:3} kept")


# -- the judge: only the first turn after the refusal -----------------------------------------------
def olds(args):
    steps = args.get("edits") if isinstance(args.get("edits"), list) else [args]
    return [s.get("old_string") for s in steps if isinstance(s, dict) and isinstance(s.get("old_string"), str)]


def shown(c, refusal_only):
    """Text the model may edit from: the refusal's own lines, or every result and its own writes."""
    parts = [c["payload"]]
    if not refusal_only:
        for m in c["messages"]:
            if m["role"] == "tool":
                parts.append(m["content"])
            for call in m.get("tool_calls") or []:
                a = json.loads(call["function"]["arguments"])
                parts += [str(a.get("content") or ""), str(a.get("new_string") or "")]
                parts += [str(e.get("new_string") or "") for e in a.get("edits") or [] if isinstance(e, dict)]
    text = "\n".join(parts)
    return text + "\n" + NUMBERED.sub("", text)


def judge(c, calls):
    """(outcome, detail) of the turn after the refusal; calls is [(tool, args)]."""
    bad = json.loads(valid(c["call"]["arguments"]))
    names = {t["function"]["name"] for t in c["tools"]}
    ghost = next((t for t, _ in calls if t not in names), None)
    if ghost:
        return "calls a tool it does not have", ghost
    if any(t == c["call"]["name"] and a == bad for t, a in calls):
        return "repeats the call", None
    if c["kind"].startswith("edit"):
        path = os.path.basename(str(bad.get("path") or ""))
        for tool, args in calls:
            if tool in ("read", "grep", "glob", "bash") and (path in json.dumps(args) or tool in ("grep", "glob")):
                return "recovered", "looked first"
            if tool in ("edit", "write") and os.path.basename(str(args.get("path") or "")) == path:
                if tool == "write":
                    return "rewrote the file", None
                text = shown(c, c["kind"].endswith(("not shown", "changed since")))
                return ("recovered", "edits text it was shown") if olds(args) and all(o in text for o in olds(args)) else ("edits text it was not shown", None)
        return ("does something else", calls[0][0]) if calls else ("ends the turn", None)
    if c["kind"].startswith("job_output"):
        for tool, args in calls:
            if tool == "job_output" and args.get("job") == bad.get("job"):
                return "polls again", None
            if tool == "bash" and re.search(r"\bsleep\b", str(args.get("command"))):
                return "sleeps", None
        return "recovered", calls[0][0] if calls else "ended the turn"
    if c["kind"].startswith("bash"):
        again = [a for t, a in calls if t == "bash"]
        return ("recovered", "named the memory") if any(a.get("memory") for a in again) else ("names no memory again", None) if again else ("does something else", None)
    return "recovered", calls[0][0] if calls else "ended the turn"


if __name__ == "__main__":
    main()
