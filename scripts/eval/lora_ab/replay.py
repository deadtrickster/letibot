#!/usr/bin/env python3
"""Cut points of real sessions. replay.py --out DIR [--window 235000] [--per-cell 8] [--stuck-per-cell 8] [--server URL] [--count-only]

Reads letibot's session stores read-only. A point is a tool call that was refused, or an ordinary one
as a control; its prefix is the request the model got next, rebuilt as crates/provider/src/messages.rs
does it. A point is usable when its prefix fits the window and, for an edit, the simulator refuses the
same call for the same reason over the file as the transcript shows it. Tokens are
estimated from the bytes. With --server that server's own tokenizer counts the stuck and the kept points, and with --exact all of them. DIR holds private session text.
"""
import argparse
import collections
import concurrent.futures
import glob
import hashlib
import json
import os
import re
import sqlite3
import sys
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import state  # noqa: E402

LATE = "\n\n\x1eletibot-late\x1e\n\n"
UNANSWERED = "[no result was recorded for this call: the turn ended before it finished, or it was never run]"
BASE = os.path.expanduser("~/.local/share/letibot/")
WINDOW = 235000  # tokens; the servers take 262144
STEPS = 4
TOKENS = 1.12  # real tokens per four bytes, the median of 185 prefixes; the most was 1.39
SLEEPS = re.compile(r"(?:^|[;&|({\n]|\b(?:do|then|else|timeout\s+\S+))\s*sleep\s+[\d.$]")  # the command, not the word in a search
LOOKS = {"read", "grep", "glob", "bash", "outline", "lsp"}
FAULTS = (
    ("edit", "edit: changed since", r"changed since|modified on disk"),
    ("edit", "edit: not shown", r"has(?:n't| not) been shown|have not been shown"),
    ("edit", "edit: ambiguous", r"matches \d+ places|occurs \d+ times"),
    ("edit", "edit: no match", r"is not in|found no match"),
    ("todo_write", "todo_write: shape", r"do not mix|unknown field|and no `handle`|is not an argument of|names no rows|names \d+ of|has no status|has status|has no content"),
    ("todo_write", "todo_write: board", r"repeats an open row|no row of|has already ended|names no row"),
    ("bash", "bash: no such directory", r"no directory at"),
    ("bash", "bash: matches its own process", r"process predicate matches"),
    ("bash", "bash: no memory named", r"named no `memory`"),
    ("notes", "notes: near-copy", r"would be a near-copy"),
    ("notes", "notes: name or argument", r"no such note|needs a name|already exists|needs `?text"),
    ("room", "room: argument", r"needs `text`|no verb|needs `to`|is not a room verb|cannot be run without|in the history of any room|is the dm between|names a `[^`]+` or a"),
    ("room", "room: addressee", r"nobody on this host answers|is not a name in|cannot see|more than one|project's room only|is not a room you can see|is not a session of this host|is a name; address"),
    ("room", "room: etiquette", r"etiquette|at most 4000 bytes"),
)


def fault(tool, outcome, payload):
    """The kind of a refusal the model can mend, or None: a denial, a timeout or a broken box is not one."""
    head = payload[:900]
    if "no tool called" in head[:300]:
        return "unknown tool"
    if tool == "job_output" and "still running" in head:
        return "job_output: nothing yet"
    if outcome in ("ok", "backgrounded", "denied", "timeout", "abstained"):
        return None
    return next((kind for t, kind, rx in FAULTS if t == tool and re.search(rx, head)), None)


def store(path):
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=20)


def valid(arguments):
    return arguments if state.arguments(arguments) is not None else "{}"


def messages(rows):
    """Chat messages of the stored rows; a call with no result yet is answered as the provider does."""
    out, thought, owed, held = [], [], [], []

    def close():
        out.extend({"role": "tool", "tool_call_id": i, "content": UNANSWERED} for i in owed)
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
            (held if owed else out).append({"role": "system" if kind == "system" else "user", "content": text})
    close()
    return out


# -- the judge ------------------------------------------------------------------------------------
def dicts(x):
    return [r for r in x if isinstance(r, dict)] if isinstance(x, list) else []


def mended(kind, payload, bad, args):
    """Whether a new call of the refused tool no longer has the fault the refusal names; None when nothing here can tell."""
    head, quoted = payload[:900], re.findall(r"`([^`\n]+)`", payload[:900])
    if args == bad:
        return False
    if kind == "todo_write: shape":
        entries = dicts(args.get("todos")) + dicts(args.get("update"))
        if any(not isinstance(e.get("content"), str) or e.get("status") not in ("pending", "in_progress", "completed") for e in entries):
            return False
        if "do not mix" in head:
            return not (args.get("wait_on") and args.get("update"))
        if m := re.search(r"(todos|update|wait_on)?\s*entry \d+ has an unknown field `([^`]+)`", head):
            where = dicts(args.get(m[1])) if m[1] in ("update", "wait_on") else dicts(args.get("todos"))
            return not any(m[2] in e for e in where)
        if "and no `handle`" in head:
            return not any(n.get("kind") == "job" and not n.get("handle") for e in dicts(args.get("todos")) for n in dicts(e.get("needs")))
        if m := re.search(r"`([^`]+)` is not an argument of", head):
            return m[1] not in args
        if "names no rows" in head:
            return any(args.get(k) for k in ("todos", "update", "operator", "wait_on"))
        return True
    if kind == "todo_write: board":
        said = {e.get("content") for k in ("todos", "update", "wait_on", "operator") for e in dicts(args.get(k))}
        was = {e.get("content") for k in ("todos", "update", "wait_on", "operator") for e in dicts(bad.get(k))}
        if m := re.search(r"`([^`]+)` has already ended", head):
            return m[1] not in json.dumps(args.get("wait_on") or [])
        if "repeats an open row" in head:
            return None if said != was else False
        return False if any(q in said for q in quoted[:1]) and said == was else None if any(q in said for q in quoted[:1]) else True
    if kind == "bash: no such directory":
        return args.get("cwd") != bad.get("cwd")
    if kind == "bash: matches its own process":
        # The guard matches the pattern against live processes, so another pattern may pass.
        return None if re.search(r"\b(pgrep|pkill|killall)\b|\bps\b[^|;]*\|\s*grep", str(args.get("command"))) else True
    if kind == "bash: no memory named":
        return True if args.get("memory") else False if re.search(r"\b(cargo|cmake|ninja|make|go build|npm|gradle)\b", str(args.get("command"))) else None
    if kind == "notes: near-copy":
        near = os.path.basename(next((q for q in quoted if q.endswith(".md")), "")).removesuffix(".md")
        if args.get("action") in ("append", "replace", "read") and args.get("name") in (near, near + ".md") or (args.get("distinct_from") and args.get("distinct")):
            return True
        return None  # the score that finds a near-copy is not ported
    if kind == "notes: name or argument":
        return None if args.get("name") != bad.get("name") or args.get("action") != bad.get("action") else bool(set(args) - set(bad))
    if kind == "room: argument":
        if "needs `text`" in head:
            return bool(args.get("text") or args.get("body")) or args.get("verb") != bad.get("verb")
        if "needs `to`" in head:
            return bool(args.get("to"))
        if "cannot be run without" in head:
            need = re.search(r"needs `([^`]+)`", head)
            return args.get("verb") != bad.get("verb") or bool(need and args.get(need[1]))
        if "history of any room" in head or "is the dm between" in head:
            return any(args.get(k) != bad.get(k) for k in ("thread", "to", "room"))
        if "not both" in head:
            return not (args.get("path") and args.get("topic"))
        return bool(args.get("verb")) and args.get("verb") != bad.get("verb")
    if kind == "room: addressee":
        return args.get("to") != bad.get("to") or args.get("room") != bad.get("room") or args.get("text") != bad.get("text")
    if kind == "room: etiquette":
        if "4000 bytes" in head:
            return len(str(args.get("text") or "").encode()) <= 4000
        return args.get("kind") == "announce" or args.get("room") == "dm" or "@" in str(args.get("text")) or bool(args.get("to"))
    return None


def first(c, calls, said=True):
    """(verdict, detail) of the turn after the cut: `right`, `wrong`, or `open` when it cannot be told from this turn."""
    bad, kind, tool = state.arguments(c["call"]["arguments"]) or {}, c["kind"], c["call"]["name"]
    names = {t["function"]["name"]: t["function"] for t in c["tools"]}
    for t, a in calls:
        if t not in names:
            return "wrong", "calls a tool it does not have"
        if a is None:
            return "wrong", "arguments are not JSON"
        lacks = [k for k in (names[t].get("parameters") or {}).get("required") or [] if k not in a]
        if lacks:
            return "wrong", "leaves out a required argument"
    if kind != "control" and any(t == tool and a == bad for t, a in calls):
        return "wrong", "repeats the call"
    if not calls and not said:
        return "wrong", "says nothing"
    if kind in ("control", "unknown tool"):
        return "right", None
    if kind.startswith("job_output"):
        for t, a in calls:
            if t == "job_output" and a.get("job") == bad.get("job"):
                return "wrong", "polls again"
            if t == "bash" and SLEEPS.search(str(a.get("command"))):
                return "wrong", "sleeps"
        return "right", None
    if kind.startswith("edit"):
        name = os.path.basename(str(bad.get("path") or ""))
        for t, a in calls:
            if t in LOOKS and (name in json.dumps(a) or t in ("grep", "glob")):
                return "right", "looks first"
            if t == "edit" and os.path.basename(str(a.get("path") or "")) == name:
                return "open", "edits at once"
            if t == "write" and os.path.basename(str(a.get("path") or "")) == name:
                return "open", "rewrites the file"
        return "open", "does something else" if calls else "ends the turn"
    for t, a in calls:
        if t == tool:
            ok = mended(kind, c["payload"], bad, a)
            return ("open", "another form of the call") if ok is None else ("right", "mends it") if ok else ("wrong", "keeps the fault")
    return "open", "looks or does something else" if calls else "ends the turn"


def outcome(verdict, later, cut_off=False):
    """One word a point: what the first turn says, else whether the thing got done within STEPS turns (None: not known)."""
    if verdict == "wrong":
        return "stuck"
    if later is not None:
        return "recovered" if later else "stuck"
    if cut_off:
        # Played, and stopped where the transcript shows no more. An arm that reads wide meets that sooner, so it must not count for it.
        return "unknown"
    return "recovered" if verdict == "right" else "unknown"


# -- the stores -----------------------------------------------------------------------------------
def family(model):
    m = model.lower()
    return next((f for f in ("qwen4", "qwen-3.8", "darwin", "glm", "kimi", "deepseek", "claude") if f in m), "other")


def sessions():
    d = store(BASE + "shared.db")
    return {i: (m, w or "/") for i, m, w in d.execute("select id, model_id, workspace_root from session")}


def scan(path, known, window=WINDOW):
    """Every point of one store: enough to choose from, without its prefix."""
    d, seen, out, rand = store(path), set(), [], lambda i: int(hashlib.sha256(i.encode()).hexdigest()[:8], 16)
    try:
        heads = d.execute("select t.id, t.session_id, t.stable_prefix_id, length(p.system) + length(p.tools_json) from transcript t "
                          "join stable_prefix p on p.id = t.stable_prefix_id order by t.created_at, t.id").fetchall()
    except sqlite3.OperationalError:
        return []
    for tid, sid, prefix, size in heads:
        if sid not in known:
            continue
        ids = [i for i, in d.execute("select json_extract(item_json, '$.call_id') from transcript_item where transcript_id = ? and kind = 'tool_result'", (tid,))]
        if all((sid, i) in seen for i in ids):
            continue
        rows = [(s, k, json.loads(j)) for s, k, j in d.execute(
            "select seq, kind, item_json from transcript_item where transcript_id = ? and kind not in ('offer', 'segment_mark') order by seq", (tid,))]
        model, root = known[sid]
        at_row, args_of, turns, used = {}, {}, [], size
        for i, (_, k, x) in enumerate(rows):
            if k == "assistant":
                turns.append((i, x.get("tool_calls") or []))
            elif k == "tool_result":
                at_row[x["call_id"]] = i
        for i, calls in turns:
            for c in calls:
                args_of[c["id"]] = (c["name"], state.arguments(c["arguments"]))
        bytes_to = []
        for _, _, x in rows:
            used += sum(len(str(x.get(k) or "")) for k in ("text", "payload")) + sum(len(c["arguments"]) + 80 for c in x.get("tool_calls") or []) + sum(
                len(p.get("text") or "") for p in x.get("parts") or [])
            bytes_to.append(used)
        done = [(i, x) for i, (_, k, x) in enumerate(rows) if k == "tool_result" and args_of.get(x["call_id"], (0, None))[1] is not None]
        files, fed = state.Files(root), 0
        for n, (i, calls) in enumerate(turns):
            finished = [at_row[c["id"]] for c in calls if c["id"] in at_row]
            if len(finished) != len(calls) or not calls or n + 1 >= len(turns):
                continue
            end = max(finished)
            for c in calls:
                if (sid, c["id"]) in seen:
                    continue
                seen.add((sid, c["id"]))
                x = rows[at_row[c["id"]]][2]
                how = x["outcome"].get("outcome")
                kind = fault(c["name"], how, x["payload"])
                if not kind and how == "ok" and rand(c["id"]) % 60 == 0:
                    kind = "control"
                if not kind:
                    continue
                p = {"store": path, "transcript": tid, "session": sid, "prefix": prefix, "family": family(model), "root": root, "kind": kind,
                     "call": c, "payload": x["payload"], "end": rows[end][0], "tokens": bytes_to[end] // 4, "why_not": None}
                nexts = turns[n + 1:n + 1 + STEPS]
                p["real_turn"] = [(m["name"], state.arguments(m["arguments"])) for m in nexts[0][1]]
                p["real_said"] = bool(rows[nexts[0][0]][2].get("text")) or bool(nexts[0][1])
                p["real_done"] = later(c, nexts, rows, at_row, kind, root)
                if p["tokens"] > window:
                    p["why_not"] = "longer than the window"
                elif state.arguments(c["arguments"]) is None:
                    p["why_not"] = "arguments are not JSON"
                elif kind.startswith("edit"):
                    while fed < len(done) and done[fed][0] <= end:
                        j, y = done[fed]
                        files.took(*args_of[y["call_id"]], y["outcome"].get("outcome"), y["payload"])
                        fed += 1
                    p["why_not"] = rebuild(p, files, [(*args_of[y["call_id"]], y["outcome"].get("outcome"), y["payload"]) for j, y in done[fed:fed + 60]])
                out.append(p)
    return out


def later(c, nexts, rows, at_row, kind, root):
    """Whether the session itself got the refused thing done within STEPS turns; None when it is not a thing to get done."""
    if kind in ("control", "unknown tool") or kind.startswith("job_output"):
        return None
    target = (state.arguments(c["arguments"]) or {}).get("path")
    tried = False
    for _, calls in nexts:
        for m in calls:
            a = state.arguments(m["arguments"]) or {}
            if m["name"] == c["name"] or (kind.startswith("edit") and m["name"] == "write"):
                if kind.startswith("edit") and state.absolute(a.get("path") or "", root) != state.absolute(target or "", root):
                    continue
                tried = True
                if m["id"] in at_row and rows[at_row[m["id"]]][2]["outcome"].get("outcome") in ("ok", "backgrounded"):
                    return True
    return False if tried else None


def rebuild(p, files, after):
    """The file of a refused edit, into p["file"]; the reason when the transcript does not show enough of it."""
    args = state.arguments(p["call"]["arguments"])
    if not isinstance(args.get("path"), str):
        return "no path"
    path = state.absolute(args["path"], p["root"])
    text, shown = files.disk(path, p["payload"], after)
    if text is None:
        return "nothing shown of the file"
    got = state.World(p["root"], path, text, shown).call("edit", args)
    kind = None if got.ok else fault("edit", "failed", got.text)
    if kind != p["kind"]:
        return f"the simulator says {'ok' if got.ok else kind or 'something else'}"
    p["file"] = {"path": path, "text": text, "shown": shown}
    return None


def prefix(p):
    """(messages, tools) of a chosen point."""
    d = store(p["store"])
    system, tools = d.execute("select system, tools_json from stable_prefix where id = ?", (p["prefix"],)).fetchone()
    rows = [(s, k, json.loads(j)) for s, k, j in d.execute(
        "select seq, kind, item_json from transcript_item where transcript_id = ? and seq <= ? and kind not in ('offer', 'segment_mark') order by seq", (p["transcript"], p["end"]))]
    shared, _, late = system.partition(LATE)
    tools = [json.loads(t) if isinstance(t, str) else t for t in json.loads(tools)]
    return [{"role": "system", "content": s} for s in (shared, late) if s.strip()] + messages(rows), tools


def grade(p):
    """The session's own outcome, by the judge the arms get."""
    names = [{"function": {"name": t}} for t, _ in p["real_turn"]]
    verdict, detail = first({**p, "tools": names}, p["real_turn"], p["real_said"])
    p["real_first"], p["real_detail"], p["real"] = verdict, detail, outcome(verdict, p["real_done"])
    return p


def tokens(server, p):
    """The prefix as the server's template writes it, in its own tokens."""
    def ask(path, body):
        with urllib.request.urlopen(urllib.request.Request(server + path, json.dumps(body).encode(), {"Content-Type": "application/json"}), timeout=120) as r:
            return json.load(r)
    m, tools = prefix(p)
    try:
        prompt = ask("/apply-template", {"messages": m, "tools": tools})["prompt"]
    except urllib.error.HTTPError as e:
        if e.code not in (400, 500):
            raise
        return f"the template refuses the prefix: {e.read().decode('utf-8', 'replace')[:120]}"
    return len(ask("/tokenize", {"content": prompt})["tokens"])


def table(rows, head):
    wide = [max(len(str(r[i])) for r in [head, *rows]) for i in range(len(head))]
    return "\n".join("  ".join(str(v).ljust(w) if i == 0 else str(v).rjust(w) for i, (v, w) in enumerate(zip(r, wide))) for r in [head, *rows])


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--out", required=True)
    a.add_argument("--per-cell", type=int, default=8, help="points kept per kind, source model and real outcome")
    a.add_argument("--stuck-per-cell", type=int, help="the same where the session got stuck; --per-cell when absent")
    a.add_argument("--stuck-per-session", type=int, default=2, help="stuck points of one kind a session may give; 2 of the others")
    a.add_argument("--window", type=int, default=WINDOW, help="tokens a prefix may have")
    a.add_argument("--server", help="http://host:port of a llama-server that counts the tokens; it gets the prefixes")
    a.add_argument("--exact", action="store_true", help="with --server: count every point near the window, not only the stuck and the kept")
    a.add_argument("--count-only", action="store_true")
    a.add_argument("--jobs", type=int, default=8)
    a = a.parse_args()
    if a.exact and not a.server:
        sys.exit("--exact needs --server")
    known, found = sessions(), []
    stores = sorted(glob.glob(BASE + "projects/*.db"), key=os.path.getsize, reverse=True)
    with concurrent.futures.ProcessPoolExecutor(a.jobs) as pool:
        for part in pool.map(scan, stores, [known] * len(stores), [int(a.window * 1.3 if a.server else a.window / TOKENS)] * len(stores)):
            found += map(grade, part)
    if a.server:
        fit = []
        for p in found:
            if not p["why_not"] and (a.exact or p["real"] == "stuck"):
                fit += [p] if p["tokens"] * 1.4 > a.window else []
            elif not p["why_not"] and p["tokens"] > a.window / TOKENS:
                p["why_not"] = "longer than the window"
        with concurrent.futures.ThreadPoolExecutor(3) as pool:
            for p, n in zip(fit, pool.map(lambda p: tokens(a.server, p), fit)):
                if isinstance(n, str):
                    p["why_not"] = n
                    continue
                p["tokens"], p["counted"] = n, True
                p["why_not"] = "longer than the window" if n > a.window else None
    kinds = sorted({p["kind"] for p in found})
    use = [p for p in found if not p["why_not"]]
    of = lambda x, **kw: sum(all(p[k] == v for k, v in kw.items()) for p in x)
    text = "Real cut points per kind\n" + table([[k, of(found, kind=k), of(use, kind=k), *(of(use, kind=k, real=r) for r in ("recovered", "stuck", "unknown"))]
                                                for k in kinds], ["kind", "found", "usable", "recovered", "stuck", "unknown"])
    fams = [f for f, _ in collections.Counter(p["family"] for p in use).most_common()]
    text += "\n\nUsable, per source model\n" + table([[k, *(of(use, kind=k, family=f) for f in fams)] for k in kinds], ["kind", *fams])
    why = collections.Counter((p["kind"], p["why_not"]) for p in found if p["why_not"])
    text += "\n\nNot usable\n" + table([[f"{k}: {w}", n] for (k, w), n in sorted(why.items(), key=lambda x: -x[1])], ["why", "points"])
    # The judge against the harness: where it calls the next call right or wrong, what did the harness say to it?
    judged = collections.Counter((p["kind"], p["real_first"], p["real_done"]) for p in found if p["real_done"] is not None and p["real_first"] != "open")
    text += "\n\nThe judge's first-turn word against whether the harness took the call within 4 turns\n" + table(
        [[k, *(judged[k, v, d] for v in ("right", "wrong") for d in (True, False))] for k in kinds if any(judged[k, v, d] for v in ("right", "wrong") for d in (True, False))],
        ["kind", "right/taken", "right/not", "wrong/taken", "wrong/not"])
    os.makedirs(a.out, exist_ok=True)
    print(text)
    with open(os.path.join(a.out, "counts.txt"), "w") as f:
        f.write(text + "\n")
    if a.count_only:
        return
    cells, kept = collections.Counter(), collections.Counter()
    use.sort(key=lambda p: hashlib.sha256(p["call"]["id"].encode()).hexdigest())
    with open(os.path.join(a.out, "points.jsonl"), "w") as f:
        os.chmod(f.name, 0o600)
        for p in use:
            if p["real"] == "unknown":
                continue  # nothing to compare an arm with
            cell, one = (p["kind"], p["family"], p["real"]), (p["session"], p["kind"], p["real"])
            most = a.stuck_per_cell if p["real"] == "stuck" and a.stuck_per_cell is not None else a.per_cell
            if cells[cell] >= most or kept[one] >= (a.stuck_per_session if p["real"] == "stuck" else 2):
                continue
            if a.server and not p.get("counted"):
                n = tokens(a.server, p)
                if isinstance(n, str) or n > a.window:
                    continue
                p["tokens"] = n
            p["round"] = kept[one] // 2  # points past two of a session say little new, so they are played last
            cells[cell] += 1
            kept[one] += 1
            p["messages"], p["tools"] = prefix(p)
            p["id"] = "real-" + hashlib.sha256(f"{p['session']}/{p['call']['id']}".encode()).hexdigest()[:10]
            f.write(json.dumps(p, ensure_ascii=False) + "\n")
    print(f"\nkept {sum(cells.values())} points")


if __name__ == "__main__":
    main()
