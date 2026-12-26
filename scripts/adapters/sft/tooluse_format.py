"""One tool-use row as a chat: the same messages for SFT, the held-out eval and the teacher-forced eval.

A row is a refused or looping call and the call that should have followed. The chat is a short system
line, the incoming room header (no body) as the user turn, the earlier calls of a read loop, the bad
call and the tool's reply; the target is the corrected call, or an empty assistant turn when the
correction is to end the turn. Only the row's own tools are offered, so a row stays near 1k tokens.

Strings the miner cut (" [...]") or elided ("[elided: ...]") cannot be learned or matched whole: SFT
masks them out of the loss, and scoring takes the cut string as a prefix and an elided value as
anything.
"""
import json

from tool_schemas import api_name

SYSTEM = ("You are a letibot session. You act through the tools offered here, one call at a time. "
          "Read each tool reply before the next call.")
CUT = " [...]"
ELIDED = "[elided: "


def kind(row):
    """Stratum: the pattern with its tool, e.g. `selfcorrect:edit:stale_or_precondition` or `edit_before_read`."""
    return row["pattern"]


def target_tool(row):
    return row["corrected_action"].get("tool", "none")


def _call(i, tool, args):
    return {"id": f"call_{i}", "type": "function",
            "function": {"name": api_name(tool), "arguments": json.dumps(args, ensure_ascii=False)}}


def tools_for(row, schemas):
    names = [row["bad_action"]["tool"]]
    t = row["corrected_action"].get("tool")
    if t and t not in names:
        names.append(t)
    out = []
    for n in names:
        s = schemas[n]
        out.append({"type": "function",
                    "function": {"name": s["name"], "description": s["description"], "parameters": s["parameters"]}})
    return out


def messages(row):
    """The prompt messages, without the target."""
    ctx = row.get("context") or {}
    user = f"Room message arrived: {ctx['incoming']}" if ctx.get("incoming") else "Continue with the task."
    msgs = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": user}]
    bad = row["bad_action"]
    n = 0
    for args in bad.get("preceded_by") or []:
        n += 1
        msgs.append({"role": "assistant", "content": "", "tool_calls": [_call(n, bad["tool"], args)]})
        msgs.append({"role": "tool", "tool_call_id": f"call_{n}", "content": "[earlier result, already read]"})
    if row.get("tool_reply") is not None:
        n += 1
        msgs.append({"role": "assistant", "content": "", "tool_calls": [_call(n, bad["tool"], bad.get("args", {}))]})
        msgs.append({"role": "tool", "tool_call_id": f"call_{n}", "content": row["tool_reply"]})
    return msgs


def target(row):
    """The assistant turn to learn: the corrected call, or an empty turn for `none`."""
    ca = row["corrected_action"]
    if "tool" not in ca:
        return {"role": "assistant", "content": ""}
    n = len(row["bad_action"].get("preceded_by") or []) + 2
    return {"role": "assistant", "content": "", "tool_calls": [_call(n, ca["tool"], ca.get("args", {}))]}


def masked_spans(row):
    """Strings of the target the loss skips: cut strings (the cut point is unknowable) and elided values.
    Each is given as it is written raw (a top-level string argument) and JSON-escaped (inside a list or
    object, which the template writes with `tojson`)."""
    out = []

    def walk(v):
        if isinstance(v, str):
            if v.endswith(CUT) or v.startswith(ELIDED):
                out.append(v)
                out.append(json.dumps(v, ensure_ascii=False)[1:-1])
        elif isinstance(v, dict):
            for x in v.values():
                walk(x)
        elif isinstance(v, list):
            for x in v:
                walk(x)

    walk(row["corrected_action"].get("args", {}))
    return sorted(set(out), key=len, reverse=True)


def for_template(msgs):
    """The same messages with call arguments as objects: the HF template writes each argument as a
    `<parameter=...>` block and refuses a JSON string."""
    out = []
    for m in msgs:
        if m.get("tool_calls"):
            m = dict(m, tool_calls=[dict(c, function=dict(c["function"], arguments=json.loads(c["function"]["arguments"])))
                                    for c in m["tool_calls"]])
        out.append(m)
    return out


# --- scoring ---------------------------------------------------------------------------------------

def _match(ref, got):
    if isinstance(ref, str):
        if ref.startswith(ELIDED):
            return True
        if ref.endswith(CUT):
            return isinstance(got, str) and got.startswith(ref[: -len(CUT)])
        return isinstance(got, str) and got.strip() == ref.strip()
    if isinstance(ref, bool) or ref is None:
        return got == ref
    if isinstance(ref, (int, float)):
        return isinstance(got, (int, float)) and not isinstance(got, bool) and got == ref
    if isinstance(ref, list):
        return isinstance(got, list) and len(got) == len(ref) and all(_match(r, g) for r, g in zip(ref, got))
    if isinstance(ref, dict):
        return isinstance(got, dict) and all(k in got and _match(v, got[k]) for k, v in ref.items())
    return got == ref


def _type_ok(schema, v):
    t = schema.get("type")
    if t is None:
        return True
    ts = t if isinstance(t, list) else [t]
    py = {"string": str, "integer": int, "number": (int, float), "boolean": bool, "array": list, "object": dict,
          "null": type(None)}
    for name in ts:
        want = py.get(name)
        if want is None:
            return True
        if isinstance(v, bool) and name in ("integer", "number"):
            continue
        if isinstance(v, want):
            return True
    return False


def schema_errors(schema, v, path="$"):
    """A small JSON-schema check: type, required, enum, items, and unknown keys only where the schema
    forbids them (the tools ignore extra keys)."""
    errs = []
    if isinstance(v, str) and (v.startswith(ELIDED) or v.endswith(CUT)):
        return errs
    if not _type_ok(schema, v):
        return [f"{path}: not {schema.get('type')}"]
    if "enum" in schema and v not in schema["enum"]:
        errs.append(f"{path}: {str(v)[:40]!r} not in enum")
    if isinstance(v, dict):
        props = schema.get("properties")
        for k in schema.get("required", []):
            if k not in v:
                errs.append(f"{path}: missing {k}")
        if props is not None:
            for k, x in v.items():
                if k in props:
                    errs += schema_errors(props[k], x, f"{path}.{k}")
                elif schema.get("additionalProperties") is False:
                    errs.append(f"{path}: unknown key {k}")
    if isinstance(v, list) and isinstance(schema.get("items"), dict):
        for i, x in enumerate(v):
            errs += schema_errors(schema["items"], x, f"{path}[{i}]")
    for alt in ("anyOf", "oneOf"):
        if alt in schema and not any(not schema_errors(s, v, path) for s in schema[alt]):
            errs.append(f"{path}: matches no {alt}")
    return errs


def read_covers(ca, name, args):
    """A `read` of the same path whose window holds the reference's lines: the refusal named a range,
    and reading more of the file around it serves the same next edit."""
    ref = ca.get("args", {})
    if ca.get("tool") != "read" or name != "read" or "offset" not in ref or args.get("path") != ref.get("path"):
        return False
    lo, n = args.get("offset", 1), args.get("limit", 200)
    if not isinstance(lo, int) or not isinstance(n, int):
        return False
    return lo <= ref["offset"] and lo + n >= ref["offset"] + ref.get("limit", 1)


def score(row, message, schemas):
    """Grade the model's reply against the row's corrected action.

    pass = for a call: one parsed call, right name, every reference argument matched (cut strings as a
    prefix, elided values as anything) and the arguments schema-valid; for `none`: no call at all.
    `pass_lenient` also takes a `read` whose window covers the reference range. `repeat` marks a
    reply that sends the refused call again unchanged."""
    ca = row["corrected_action"]
    calls = (message or {}).get("tool_calls") or []
    out = {"id": row["id"], "kind": kind(row), "tool": target_tool(row), "family": row.get("family"),
           "n_calls": len(calls), "parse_ok": True, "name_ok": False, "args_ok": False, "schema_ok": False,
           "repeat": False, "pass": False, "pass_lenient": False, "why": ""}
    if "tool" not in ca:
        out["refusal_row"] = True
        out["pass"] = out["pass_lenient"] = out["name_ok"] = out["args_ok"] = out["schema_ok"] = not calls
        out["why"] = "ended the turn" if not calls else f"called {calls[0]['function'].get('name')}"
        return out
    out["refusal_row"] = False
    if not calls:
        out["why"] = "no call"
        return out
    fn = calls[0].get("function") or {}
    name = fn.get("name")
    try:
        args = json.loads(fn.get("arguments") or "{}")
    except (TypeError, ValueError):
        out["parse_ok"] = False
        out["why"] = "arguments are not JSON"
        return out
    if not isinstance(args, dict):
        out["parse_ok"] = False
        out["why"] = "arguments are not an object"
        return out
    out["repeat"] = name == api_name(row["bad_action"]["tool"]) and args == row["bad_action"].get("args")
    out["name_ok"] = name == api_name(ca["tool"])
    if not out["name_ok"]:
        out["why"] = f"called {name}, want {api_name(ca['tool'])}"
        return out
    out["args_ok"] = _match(ca.get("args", {}), args)
    errs = schema_errors(schemas[ca["tool"]]["parameters"], args)
    out["schema_ok"] = not errs
    out["pass"] = out["args_ok"] and out["schema_ok"] and len(calls) == 1
    out["pass_lenient"] = out["pass"] or (out["schema_ok"] and len(calls) == 1 and read_covers(ca, name, args))
    if not out["args_ok"]:
        out["why"] = "arguments differ" + (" (repeated the refused call)" if out["repeat"] else "")
    elif errs:
        out["why"] = "schema: " + "; ".join(errs[:3])
    elif len(calls) != 1:
        out["why"] = f"{len(calls)} calls"
    else:
        out["why"] = "ok"
    return out
