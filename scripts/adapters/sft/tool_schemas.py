#!/usr/bin/env python3
"""Tool schemas for the tool-use set, read from a letibot source tree.

    tool_schemas.py CRATES_DIR DATASET.jsonl OUT.json

Each builtin declares `ToolSchema::new(name, description, json!({...}), access)`. This reads those
calls without compiling: string literals, `format!`/`concat!` text, and the `json!` body as JSON.
A value the macro takes from a Rust expression is left out of its schema and listed under
`unresolved`. Tools the dataset uses that no builtin declares (the MCP tools of the cc surface) get
a schema built from the argument keys and types seen in the dataset, marked `source: observed`.
"""
import json
import os
import re
import sys

MCP_PREFIX = "mcp__leticode__"


def api_name(tool):
    """The function name sent to the model: `mcp:room_dm` is not a valid one."""
    return MCP_PREFIX + tool[4:] if tool.startswith("mcp:") else tool


class Unresolved:
    def __init__(self, text):
        self.text = text


class Parser:
    def __init__(self, src, consts):
        self.s = src
        self.i = 0
        self.consts = consts
        self.unresolved = []

    def ws(self):
        while self.i < len(self.s):
            if self.s[self.i].isspace():
                self.i += 1
            elif self.s.startswith("//", self.i):
                self.i = self.s.index("\n", self.i) if "\n" in self.s[self.i:] else len(self.s)
            elif self.s.startswith("/*", self.i):
                self.i = self.s.index("*/", self.i) + 2
            else:
                break

    def peek(self, t):
        self.ws()
        return self.s.startswith(t, self.i)

    def eat(self, t):
        if not self.peek(t):
            raise ValueError(f"want {t!r} at {self.s[self.i:self.i + 40]!r}")
        self.i += len(t)

    def string(self):
        self.ws()
        m = re.compile(r'r(#*)"').match(self.s, self.i)
        if m:
            end = '"' + m.group(1)
            j = self.s.index(end, m.end())
            out = self.s[m.end():j]
            self.i = j + len(end)
            return out
        self.eat('"')
        out = []
        while True:
            c = self.s[self.i]
            if c == '"':
                self.i += 1
                return "".join(out)
            if c == "\\":
                n = self.s[self.i + 1]
                if n == "\n":
                    self.i += 2
                    while self.s[self.i] in " \t\n":
                        self.i += 1
                    continue
                self.i += 2
                if n == "u":
                    j = self.s.index("}", self.i)
                    out.append(chr(int(self.s[self.i + 1:j], 16)))
                    self.i = j + 1
                else:
                    out.append({"n": "\n", "t": "\t", "r": "\r", "0": "\0"}.get(n, n))
                continue
            out.append(c)
            self.i += 1

    def skip_expr(self):
        """A Rust expression up to the next top-level `,` or closing bracket."""
        self.ws()
        start, depth = self.i, 0
        while self.i < len(self.s):
            c = self.s[self.i]
            if c == '"':
                self.string()
                continue
            if c in "([{":
                depth += 1
            elif c in ")]}":
                if depth == 0:
                    break
                depth -= 1
            elif c == "," and depth == 0:
                break
            self.i += 1
        return self.s[start:self.i].strip()

    def text(self):
        """A description: literals, `format!`/`concat!` of literals, `.to_string()` and `&` dropped."""
        self.ws()
        if self.peek('"') or re.compile(r'r#*"').match(self.s, self.i):
            out = self.string()
            self.skip_expr()
            return out
        m = re.compile(r"(format|concat)!\s*\(").match(self.s, self.i)
        if m:
            self.i = m.end()
            parts = [self.text()]
            while self.peek(","):
                self.eat(",")
                if self.peek(")"):
                    break
                self.skip_expr()
            self.eat(")")
            self.skip_expr()
            return "".join(parts)
        expr = self.skip_expr()
        if expr in self.consts:
            return self.consts[expr]
        return Unresolved(expr)

    def value(self, path):
        self.ws()
        c = self.s[self.i]
        if c == "{":
            self.eat("{")
            out = {}
            while not self.peek("}"):
                k = self.string() if self.peek('"') else self.skip_expr()
                self.eat(":")
                v = self.value(path + [k])
                if not isinstance(v, Unresolved):
                    out[k] = v
                if self.peek(","):
                    self.eat(",")
            self.eat("}")
            return out
        if c == "[":
            self.eat("[")
            out = []
            while not self.peek("]"):
                v = self.value(path + ["[]"])
                if not isinstance(v, Unresolved):
                    out.append(v)
                if self.peek(","):
                    self.eat(",")
            self.eat("]")
            return out
        if c == '"' or re.compile(r'r#*"').match(self.s, self.i):
            s = self.string()
            rest = self.skip_expr()
            return s if not rest else Unresolved(rest)
        expr = self.skip_expr()
        if expr in ("true", "false", "null"):
            return json.loads(expr)
        if re.fullmatch(r"-?\d+(\.\d+)?", expr):
            return json.loads(expr)
        if expr in self.consts:
            return self.consts[expr]
        self.unresolved.append("/".join(map(str, path)) + " = " + expr[:80])
        return Unresolved(expr)


def consts_of(src):
    out = {}
    for m in re.finditer(r'(?:pub(?:\([a-z]+\))?\s+)?const\s+([A-Z_][A-Z0-9_]*)\s*:\s*&(?:\'static\s+)?str\s*=\s*', src):
        p = Parser(src[m.end():], {})
        try:
            out[m.group(1)] = p.string()
        except (ValueError, IndexError):
            pass
    return out


def schemas_in(path):
    src = open(path, encoding="utf-8").read()
    src = src.split("#[cfg(test)]", 1)[0]
    consts = consts_of(src)
    out = []
    for m in re.finditer(r"ToolSchema::new\(", src):
        p = Parser(src[m.end():], consts)
        try:
            name = p.text()
            p.eat(",")
            desc = p.text()
            p.eat(",")
            p.ws()
            jm = re.compile(r"(serde_json::)?json!\s*\(").match(p.s, p.i)
            if not jm:
                continue
            p.i = jm.end()
            params = p.value([])
        except (ValueError, IndexError):
            continue
        if not isinstance(name, str) or not isinstance(params, dict):
            continue
        out.append({"name": name, "description": desc if isinstance(desc, str) else "",
                    "parameters": params, "unresolved": p.unresolved,
                    "source": os.path.relpath(path)})
    return out


def observed(rows):
    """Argument keys and JSON types per tool, from every call in the set."""
    types = {"str": "string", "int": "integer", "float": "number", "bool": "boolean", "list": "array",
             "dict": "object"}
    seen = {}
    for r in rows:
        calls = [r["bad_action"], r["corrected_action"]] + [
            {"tool": r["bad_action"]["tool"], "args": a} for a in r["bad_action"].get("preceded_by") or []]
        for c in calls:
            if "tool" not in c or not isinstance(c.get("args"), dict):
                continue
            props = seen.setdefault(c["tool"], {})
            for k, v in c["args"].items():
                props.setdefault(k, set()).add(types.get(type(v).__name__, "string"))
    return {t: {"type": "object", "properties": {k: ({"type": sorted(v)[0]} if len(v) == 1 else {"type": sorted(v)})
                                                 for k, v in props.items()}}
            for t, props in seen.items()}


def main(argv):
    crates, dataset, out = argv
    found = {}
    for root, _dirs, files in os.walk(crates):
        if "/tests" in root or root.endswith("tests"):
            continue
        for f in files:
            if f.endswith(".rs") and f != "tests.rs":
                for s in schemas_in(os.path.join(root, f)):
                    found.setdefault(s["name"], s)
    rows = [json.loads(line) for line in open(dataset)]
    obs = observed(rows)
    tools = {}
    for tool, schema in sorted(obs.items()):
        if tool in found:
            s = found[tool]
            tools[tool] = {"name": api_name(tool), "description": s["description"], "parameters": s["parameters"],
                           "source": "rust:" + s["source"], "unresolved": s["unresolved"]}
        else:
            tools[tool] = {"name": api_name(tool), "description": f"letibot tool `{tool}`.", "parameters": schema,
                           "source": "observed", "unresolved": []}
    with open(out, "w") as f:
        json.dump({"crates": os.path.abspath(crates), "tools": tools}, f, indent=1, ensure_ascii=False)
    for t, s in tools.items():
        print(f"{t:28} {s['source'][:60]:60} unresolved {len(s['unresolved'])}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
