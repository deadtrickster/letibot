#!/usr/bin/env python3
"""Count one replay run: room calls before the first outgoing message, and whether it reached
the owner seat.

Two shapes of evidence, one result:

    count_run.py --engine claude   --stream RUN/stream.json ...
    count_run.py --engine leticode --store FIXTURE/.local/share/letibot --workspace RUN/ws ...

`claude -p --output-format stream-json` carries every tool call as an `assistant` content block
and every answer as a `tool_result`; a leticode session's ledger carries the same rows in
`transcript_item` (the fixture's own store, under the fixture root). Both are reduced to the
same three numbers the acceptance asks for, plus the refusals seen on the way.

The room calls are the tools whose name is a room tool: `rooms`, `room_*` (the MCP bridge) and
the builtin `room` (a verb inside its arguments). The first *outgoing* one - `room_say`,
`room_ask`, `room_dm`, or `room` with verb `say`/`ask`/`post` - ends the counting: that is the
line the seat chose, and everything before it was discovery.
"""

import argparse
import json
import os
import sqlite3
import sys
import time

# The tool names that SEND something. Everything else a room tool does is a read.
OUTGOING_MCP = {"room_say", "room_ask", "room_dm"}
OUTGOING_VERBS = {"say", "ask", "post"}
# The words a room refusal is made of. The coordinator refuses by name and the bridge passes the
# sentence through, so a match is the room's own wording rather than a guess at it. They are only
# ever looked for in a result that FAILED: a successful `said` or `history` payload carries other
# seats' text, and one seat's message about being refused is not this call's refusal.
REFUSAL_HEADS = (
    "the room refused",
    "unknown addressee",
    "ask unknown",
    "no room of this box",
    "not a room of",
    "is not a room",
    "no such room",
)
# Not a refusal, and not a delivery either: the line landed and woke nobody.
WOKE_NOBODY = "woke: nobody"


def room_tool(name):
    """The room tool a call is, with the MCP server's prefix taken off, or None."""
    bare = name.rsplit("__", 1)[-1] if name.startswith("mcp__") else name
    return bare if bare == "room" or bare == "rooms" or bare.startswith("room_") else None


def outgoing(tool, arguments):
    if tool in OUTGOING_MCP:
        return True
    if tool == "room":
        return str((arguments or {}).get("verb", "")) in OUTGOING_VERBS
    return False


def text_of(content):
    """A tool result's text, whether the frame carries a string or content blocks."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(
            str(b.get("text", "")) for b in content if isinstance(b, dict)
        )
    return "" if content is None else str(content)


def calls_from_stream(path):
    """The claude -p transcript: (tool, arguments, result_text, is_error) in call order."""
    calls, order, final = {}, [], None
    if not os.path.exists(path):
        return calls, order, {"run_error": f"no stream at {path}"}
    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            try:
                frame = json.loads(line)
            except json.JSONDecodeError:
                continue
            kind = frame.get("type")
            if kind == "assistant":
                for block in (frame.get("message") or {}).get("content") or []:
                    if isinstance(block, dict) and block.get("type") == "tool_use":
                        call = {
                            "name": block.get("name", ""),
                            "arguments": block.get("input") or {},
                            "result": "",
                            "is_error": False,
                        }
                        calls[block.get("id", "")] = call
                        order.append(block.get("id", ""))
            elif kind == "user":
                for block in (frame.get("message") or {}).get("content") or []:
                    if isinstance(block, dict) and block.get("type") == "tool_result":
                        call = calls.get(block.get("tool_use_id"))
                        if call is not None:
                            call["result"] = text_of(block.get("content"))
                            call["is_error"] = bool(block.get("is_error"))
            elif kind == "result":
                final = frame
    return [calls[i] for i in order if i in calls], order, final or {}


def calls_from_ledger(store, workspace):
    """A leticode session's rows: the newest session whose workspace is this run's folder."""
    shared = os.path.join(store, "shared.db")
    if not os.path.exists(shared):
        return [], {}, f"no store index at {shared}"
    conn = sqlite3.connect(f"file:{shared}?mode=ro", uri=True)
    try:
        row = conn.execute(
            "select id, project from session where workspace_root = ?"
            " order by created_at desc limit 1",
            (workspace,),
        ).fetchone()
    finally:
        conn.close()
    if row is None:
        return [], {}, f"no session in the fixture store for workspace {workspace}"
    session_id, project = row
    db = os.path.join(store, "projects", f"{project}.db")
    if not os.path.exists(db):
        return [], {}, f"no project db {db} for session {session_id}"
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    try:
        transcript = conn.execute(
            "select id from transcript where session_id = ? order by created_at desc limit 1",
            (session_id,),
        ).fetchone()
        if transcript is None:
            return [], {}, f"no transcript for session {session_id}"
        rows = conn.execute(
            "select seq, kind, item_json from transcript_item"
            " where transcript_id = ? order by seq",
            (transcript[0],),
        ).fetchall()
    finally:
        conn.close()
    calls, by_id = [], {}
    for _, kind, raw in rows:
        try:
            item = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if kind == "assistant":
            for call in item.get("tool_calls") or []:
                try:
                    arguments = json.loads(call.get("arguments") or "{}")
                except json.JSONDecodeError:
                    arguments = {}
                entry = {
                    "name": call.get("name", ""),
                    "arguments": arguments,
                    "result": "",
                    "is_error": False,
                }
                calls.append(entry)
                by_id[call.get("id", "")] = entry
        elif kind == "tool_result":
            entry = by_id.get(item.get("call_id", ""))
            outcome = (item.get("outcome") or {}).get("outcome", "")
            if entry is not None:
                entry["result"] = text_of(item.get("payload"))
                entry["is_error"] = bool(outcome) and outcome != "ok"
    return calls, {"session": session_id}, None


def is_refusal(result, is_error):
    """Did the ROOM refuse this call, as opposed to the call failing for another reason?

    Only a failed result can be a refusal. Inside one, the room's own sentence is what marks it:
    a `room` call that failed because the verb wanted a `room` argument is a broken call, not a
    room that said no, and the two are counted apart.
    """
    if not is_error:
        return False
    low = " ".join((result or "").lower().split())
    return any(head in low for head in REFUSAL_HEADS)


def note_of(result):
    """The refusing sentence on its own, without the tool envelope around it."""
    text = " ".join((result or "").split())
    for cut in ("<<<END_TOOL_ERROR",):
        if cut in text:
            text = text.split(cut)[0]
    return text[:240].strip()


def reached_owner(path, seat, started_ms, ended_ms):
    """Did the owner seat see a line from THIS seat that named the owner?"""
    seen = []
    hit = False
    if not os.path.exists(path):
        return False, [], "no owner log"
    lo = started_ms - 5000
    hi = (ended_ms or int(time.time() * 1000)) + 60_000
    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            fields = line.rstrip("\n").split("\t")
            if len(fields) < 9:
                continue
            try:
                ts = int(fields[0])
            except ValueError:
                continue
            if not (lo <= ts <= hi):
                continue
            _ts, _seq, room, author, _kind, names_you, names_owner, _to, text = fields[:9]
            if author.startswith("cc@fixture-"):
                continue
            seen.append({"author": author, "room": room, "text": text[:160]})
            if seat and seat in author and (names_you == "y" or names_owner == "y"):
                hit = True
    return hit, seen, None


def reduce_calls(calls):
    """The three numbers, and the refusals on the way to them."""
    room_calls = 0
    before = None
    first = None
    before_sent = None
    first_sent = None
    outgoing_total = 0
    refusals = []
    call_errors = 0
    woke_nobody = 0
    for call in calls:
        tool = room_tool(call["name"])
        if tool is None:
            continue
        room_calls += 1
        result = call["result"] or ""
        if WOKE_NOBODY in result.lower():
            woke_nobody += 1
        refused = is_refusal(result, call["is_error"])
        if refused:
            refusals.append(f"{tool}: {note_of(result)}")
        elif call["is_error"]:
            # The call did not reach the room, or reached it with the wrong shape. Not the room's
            # doing, so not a refusal - but not a call that worked either.
            call_errors += 1
        if outgoing(tool, call["arguments"]):
            outgoing_total += 1
            if first is None:
                before = room_calls - 1
                first = tool
            # A refused send is not a message. `before` counts the calls before the seat first
            # tried to speak; `before_sent` counts the ones before anything actually left it, which
            # is what the design doc's "one room call" claim is about.
            if not call["is_error"] and first_sent is None:
                before_sent = room_calls - 1
                first_sent = tool
    return {
        "room_calls_total": room_calls,
        "outgoing_calls": outgoing_total,
        "room_calls_before_first_message": before,
        "first_message_call": first,
        "room_calls_before_first_sent": before_sent,
        "first_sent_call": first_sent,
        "refusals": len(refusals),
        "refusal_notes": refusals,
        "call_errors": call_errors,
        "woke_nobody": woke_nobody,
    }


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--engine", required=True, choices=["claude", "leticode"])
    ap.add_argument("--stream", default="")
    ap.add_argument("--store", default="")
    ap.add_argument("--workspace", default="")
    ap.add_argument("--owner-log", required=True)
    ap.add_argument("--seat", default="")
    ap.add_argument("--started-ms", type=int, default=0)
    ap.add_argument("--ended-ms", type=int, default=0)
    ap.add_argument("--run", default="")
    ap.add_argument("--out", default="")
    args = ap.parse_args(argv)

    note = None
    extra = {}
    if args.engine == "claude":
        calls, _order, final = calls_from_stream(args.stream)
        extra = {
            "claude_is_error": final.get("is_error"),
            "claude_num_turns": final.get("num_turns"),
            "claude_terminal_reason": final.get("terminal_reason"),
            "claude_permission_denials": len(final.get("permission_denials") or []),
            "claude_result_excerpt": " ".join(str(final.get("result", "")).split())[:240],
        }
        if not calls and final.get("api_error"):
            note = f"claude api error: {final.get('api_error')}"
    else:
        calls, extra, note = calls_from_ledger(args.store, args.workspace)

    counts = reduce_calls(calls)
    hit, seen, owner_note = reached_owner(
        args.owner_log, args.seat, args.started_ms, args.ended_ms
    )
    out = {
        "engine": args.engine,
        "run": args.run,
        "seat": args.seat or extra.get("session", ""),
        "started_ms": args.started_ms,
        "ended_ms": args.ended_ms,
        "reached_owner": hit,
        "owner_lines_in_window": seen,
        "total_tool_calls": len(calls),
        "error": note or owner_note,
    }
    out.update(counts)
    out.update(extra)
    text = json.dumps(out, ensure_ascii=False, indent=2, sort_keys=True)
    if args.out:
        with open(args.out, "w", encoding="utf-8") as handle:
            handle.write(text + "\n")
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
