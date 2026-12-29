"""What a transcript shows of the files its session worked on: known lines, unknown lines, and the lines shown."""
import json
import os
import posixpath
import re

import sim

HOLE = "\x00"  # stands in a line nobody showed; a reply that would contain it cannot be played
ROW = re.compile(r"^[> ]?\s*(\d+)\| ?(.*)$")
WENT = re.compile(r"the file (?:went from \d+ to|is) (\d+) lines")
DIFFER = re.compile(r"lines? (\d+)[–-](\d+) differ \((\d+) line\(s\) replaced by (\d+)\)")
OF = re.compile(r"\bof (\d+)(?:;|:| line)")


def absolute(path, root):
    path = str(path)
    if path == "~" or path.startswith("~/"):
        path = os.path.expanduser("~") + path[1:]
    return posixpath.normpath(posixpath.join(root, path))


def rows_of(text):
    """The numbered lines a result shows. `read` pads the number and puts one space after the bar."""
    return {int(m[1]): m[2] for m in map(ROW.match, text.split("\n")) if m}


class File:
    def __init__(self):
        self.lines, self.total, self.shown = {}, None, {}

    def text(self):
        n = self.total or max(self.lines, default=0) + 1
        return "\n".join(self.lines.get(i, f"{HOLE}{i}") for i in range(1, n + 1)) + "\n"

    def whole(self, text, seen=True):
        self.lines = dict(enumerate(text.splitlines(), 1))
        self.total = len(self.lines)
        self.shown = dict(self.lines) if seen else {}

    def see(self, rows, total=None):
        """Lines shown now. A line that reads differently means the file moved, so older lines are dropped."""
        if any(self.lines.get(n, t) != t for n, t in rows.items()) or (total and self.total and total != self.total):
            self.lines, self.total = {}, None
        self.lines.update(rows)
        self.total = total or self.total
        self.shown.update(rows)

    def edited(self, args, payload):
        steps = args.get("edits") if isinstance(args.get("edits"), list) else [args]
        text = before = self.text()
        for s in steps:
            old, new = s.get("old_string"), s.get("new_string")
            if not isinstance(old, str) or not old or not isinstance(new, str) or text.count(old) < 1 or (text.count(old) > 1 and not s.get("replace_all")):
                text = None
                break
            text = text.replace(old, new)
        went, differ = WENT.search(payload), DIFFER.search(payload)
        if text is not None:
            self.shown = sim.World.reseat(self.shown, before, text)
            self.lines = {i: t for i, t in enumerate(text.splitlines(), 1) if HOLE not in t}
        elif differ:
            first, _, gone, came = map(int, differ.groups())

            def shift(d):
                return {(n if n < first else n + came - gone): t for n, t in d.items() if n < first or n >= first + gone}
            self.lines, self.shown = shift(self.lines), shift(self.shown)
        else:
            self.lines, self.shown = {}, {}
        rows = rows_of(payload)
        self.total = int(went[1]) if went else None
        self.lines.update(rows)
        self.shown.update(rows)


class Files:
    def __init__(self, root):
        self.root, self.files = root, {}

    def took(self, tool, args, outcome, payload):
        """One finished call of the transcript, in order."""
        path = args.get("path")
        if tool not in ("read", "edit", "write") or not isinstance(path, str):
            return
        path = absolute(path, self.root)
        f = self.files.setdefault(path, File())
        if tool == "read" and outcome == "ok":
            rows, of = rows_of(payload), OF.search(payload[:300])
            whole = not of and not args.get("ranges") and not args.get("limit") and int(args.get("offset") or 1) <= 1 and "stopped before" not in payload[:300]
            if rows:
                f.see(rows, int(of[1]) if of else max(rows) if whole else None)
        elif tool == "write" and outcome == "ok" and isinstance(args.get("content"), str):
            f.whole(args["content"])
        elif tool == "edit" and outcome == "ok":
            f.edited(args, payload)

    def disk(self, path, refusal, later):
        """(text, shown) of one file at the refusal: what the refusal shows of it, and reads after it before the next change, are newer than the rest."""
        f = self.files.get(path) or File()
        now = File()
        now.see(rows_of(refusal), None)
        for tool, args, outcome, payload in later:
            if absolute(args.get("path") or "", self.root) != path:
                continue
            if tool in ("edit", "write") and outcome == "ok":
                break
            if tool == "read" and outcome == "ok":
                of = OF.search(payload[:300])
                now.see(rows_of(payload), int(of[1]) if of else None)
        shown = dict(f.shown)
        if all(f.lines.get(n, t) == t for n, t in now.lines.items()) and (not now.total or not f.total or now.total == f.total):
            now.lines = {**f.lines, **now.lines}
            now.total = now.total or f.total
        return (now.text() if now.lines else None), shown


class World(sim.World):
    """The simulator over one real file. `unknown` is set when a reply would need what nobody showed."""

    def __init__(self, root, path, text, shown):
        super().__init__({path.lstrip("/"): text}, root)
        self.shown = {path.lstrip("/"): dict(shown)}
        self.unknown = False

    def rel(self, path):
        return absolute(path, self.root).lstrip("/")

    def call(self, tool, args):
        self.unknown = False
        if not isinstance(args, dict) or tool not in ("read", "edit", "write", "grep", "bash"):
            self.unknown = True
            return sim.Reply("", False)
        if tool == "bash":
            m = re.fullmatch(r"\s*sed -n ['\"]?(\d+),(\d+)p['\"]? (\S+)\s*", str(args.get("command")))
            if not m or self.rel(m[3]) not in self.files:
                self.unknown = True
                return sim.Reply("", False)
            out = sim.Reply("\n".join(self.files[self.rel(m[3])].splitlines()[int(m[1]) - 1:int(m[2])]) or "(no output)")
        else:
            here = self.rel(args.get("path") or ".") in self.files
            if not here or (tool == "grep" and any(HOLE in t for t in self.files.values())):
                self.unknown = True
                return sim.Reply("", False)
            out = super().call(tool, args)
        holes = any(HOLE in t for t in self.files.values())
        if HOLE in out.text or (holes and not out.ok and "is not in" in out.text[:400] + str(out.reason)):
            self.unknown = True
        return out


def arguments(raw):
    try:
        a = json.loads(raw)
    except ValueError:
        return None
    return a if isinstance(a, dict) else None
