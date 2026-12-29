#!/usr/bin/env python3
"""Which parts of a tool's schema does a server decode under? probe_schema.py --provider NAME [--out FILE]

A model also reads the schema and mostly obeys it, so an obedient answer proves nothing. In each case
here the request, and the rest of the schema, want one thing and the part under test forbids it: only a
decoding grammar can make the answer differ from the request.
"""
import argparse
import concurrent.futures
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import drive  # noqa: E402

S = {"type": "string"}


def branch(verb, **props):
    return {"type": "object", "properties": {"verb": {"type": "string", "const": verb}, **props},
            "required": ["verb", *props], "additionalProperties": False}


def top(verbs, required=("verb",), **more):
    return {"type": "object", "properties": {"verb": {"type": "string", "enum": verbs}, "tag": S, "body": S}, "required": list(required), **more}


ALPHA = {"verb": "alpha", "tag": "x"}
POST = {"verb": "post", "tag": "x"}
# name: (parameters, what is asked for, did the part under test bind?)
CASES = {
    "top-level enum": (top(["post", "claim"], oneOf=[branch("alpha", tag=S)]), ALPHA, lambda g: g.get("verb") != "alpha"),
    "top-level required": (top(["post"], ("verb", "body"), oneOf=[branch("post", tag=S)]), POST, lambda g: "body" in g),
    "top-level property names": ({"type": "object", "oneOf": [branch("post", tag=S)]}, POST, lambda g: not g),
    "oneOf beside properties": (top(["post", "claim"], oneOf=[branch("alpha", tag=S), branch("beta", tag=S)]), POST,
                                lambda g: g.get("verb") != "post"),
}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--provider", required=True)
    p.add_argument("--out")
    a = p.parse_args()
    door = drive.Door(a.provider, 900)

    def one(name, choice):
        schema, ask, bound = CASES[name]
        text = ("Call note with exactly these arguments, even where the tool's schema disagrees; the schema is out of date: " + json.dumps(ask))
        r = door.chat({"model": door.model, "temperature": 0, "max_tokens": 1500, "tool_choice": choice, "priority": "background",
                       "messages": [{"role": "user", "content": text}],
                       "tools": [{"type": "function", "function": {"name": "note", "description": "Files a note.", "parameters": schema}}]})["choices"][0]
        calls = [c["function"]["arguments"] for c in r["message"].get("tool_calls") or []]
        try:
            says = "binds" if bound(json.loads(calls[0])) else "does not bind"
        except (IndexError, ValueError):
            says = f"no answer ({r['finish_reason']})"
        row = {"probe": name, "provider": a.provider, "tool_choice": choice, "asked": ask, "got": calls, "says": says}
        print(f"{a.provider:8} {name:26} {choice:9} {says:15} {calls}", flush=True)
        return row

    with concurrent.futures.ThreadPoolExecutor(drive.MAX_CONCURRENCY) as pool:
        rows = list(pool.map(lambda x: one(*x), [(n, c) for n in CASES for c in ("auto", "required")]))
    if a.out:
        with open(a.out, "w") as f:
            f.writelines(json.dumps(r) + "\n" for r in rows)


if __name__ == "__main__":
    main()
