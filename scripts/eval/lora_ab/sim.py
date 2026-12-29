"""letibot's tools as the driver plays them, over an in-memory workspace.

A port of the rules that decide the four kinds under test: the shown-lines ledger of `read` and
`edit`, `write`'s staleness check, `todo_write`'s validation, `bash`'s missing directory and `notes`'
near-copy gate. gen.py replays every scripted call here and compares the reply with harnessd's.
`bash` runs in bubblewrap with no network and only a scratch copy of the workspace.
"""
import fnmatch
import json
import os
import posixpath
import re
import shutil
import subprocess
import tempfile
import zlib

ROOT = "/home/dev/project"
CONTEXT = 3
READ_LINES, READ_BYTES = 200, 32768
STATUSES = ("pending", "in_progress", "completed")


class Reply:
    def __init__(self, text, ok=True, reason=None):
        self.text, self.ok, self.reason = text, ok, reason


def fail(reason, body="", note=None):
    nonce = f"{zlib.crc32((reason + body).encode()):08x}"
    note = f"[note] {note}\n" if note else ""
    text = f"<<<TOOL_ERROR {nonce}>>>\noutcome: failed — {reason}\n{note}{body.rstrip()}\n<<<END_TOOL_ERROR {nonce}>>>"
    return Reply(text, False, reason)


def ok(body, *notes):
    return Reply("".join(f"[note] {n}\n" for n in notes) + body)


def size(n):
    return f"{n} B" if n < 1024 else f"{n / 1024:.1f} KiB"


def number(lines, first, mark=" "):
    return "".join(f"{i:>6}| {t}\n" for i, t in enumerate(lines, first))


def runs(nums, dash="-", single=True):
    out, nums = [], sorted(nums)
    for n in nums:
        if out and n == out[-1][1] + 1:
            out[-1][1] = n
        else:
            out.append([n, n])
    return [f"{a}{dash}{b}" if single or a != b else str(a) for a, b in out]


def span_of(before, after):
    """First changed line, last changed line before and after (1-based), from the common ends."""
    b, a = before.splitlines(), after.splitlines()
    p = 0
    while p < min(len(a), len(b)) and a[p] == b[p]:
        p += 1
    s = 0
    while s < min(len(a), len(b)) - p and a[-1 - s] == b[-1 - s]:
        s += 1
    return p + 1, len(b) - s, len(a) - s


class World:
    def __init__(self, files, root=ROOT):
        self.files, self.root = dict(files), root
        self.shown = {}  # path -> {line number: the text displayed there}
        self.hits = {}  # path -> line numbers last shown by a search
        self.whole = {}  # path -> the content at the last whole-file fact
        self.board = []  # [content, status, needs]
        self.notes = {}  # name -> {"abstract", "text"}
        self.near = {}  # name -> the note it is a near-copy of
        self.claimed = set()

    # -- paths ------------------------------------------------------------------------------
    def rel(self, path):
        path = path.replace("~/project", self.root, 1) if path.startswith("~/project") else path
        p = posixpath.normpath(posixpath.join(self.root, path))
        return posixpath.relpath(p, self.root) if (p + "/").startswith(self.root + "/") else None

    def is_dir(self, rel):
        return rel == "." or (rel is not None and any(f.startswith(rel + "/") for f in self.files))

    def listing(self, rel):
        rel = rel if self.is_dir(rel) else "."
        pre = "" if rel == "." else rel + "/"
        dirs, names = {".git/"} if rel == "." else set(), {}
        for f, t in self.files.items():
            if f.startswith(pre):
                head, _, rest = f[len(pre):].partition("/")
                if rest:
                    dirs.add(head + "/")
                else:
                    names[head] = size(len(t.encode()))
        rows = sorted([(d, d) for d in dirs] + [(n, f"{n} ({s})") for n, s in names.items()])
        return f"{rel}/ holds {len(rows)} entries:\n" + "".join(f"  {r}\n" for _, r in rows)

    def nearest_dir(self, rel):
        while rel and not self.is_dir(rel):
            rel = posixpath.dirname(rel) or "."
        return rel or "."

    # -- the ledger ---------------------------------------------------------------------------
    def mark(self, rel, first, last):
        lines = self.files[rel].splitlines()
        for n in range(first, min(last, len(lines)) + 1):
            self.shown.setdefault(rel, {})[n] = lines[n - 1]
            self.hits.get(rel, set()).discard(n)

    def described(self, rel):
        nums = [n for n in self.shown.get(rel, {}) if n not in self.hits.get(rel, set())]
        return "lines " + ", ".join(runs(nums, single=False)) if nums else None

    def uncovered(self, rel, lines, first, last, shown):
        never, moved, hit = [], [], []
        for n in range(first, last + 1):
            if n not in shown:
                never.append(n)
            elif shown[n] != lines[n - 1]:
                (hit if n in self.hits.get(rel, set()) else moved).append(n)
        return never, moved, hit

    @staticmethod
    def why(path, never, moved, hit):
        parts = []
        if never:
            parts.append(f"this session has not been shown lines {' and '.join(runs(never))} of `{path}`")
        if moved:
            parts.append(f"lines {' and '.join(runs(moved))} of `{path}` changed since this session was shown them")
        if hit:
            parts.append(f"lines {' and '.join(runs(hit))} of `{path}` were last shown by a search hit, not by a read")
        return "; ".join(parts)

    @staticmethod
    def reseat(shown, before, after):
        first, last_b, last_a = span_of(before, after)
        d = last_a - last_b
        return {(n if n < first else n + d): t for n, t in shown.items() if n < first or n > last_b}

    # -- dispatch -----------------------------------------------------------------------------
    def call(self, tool, args):
        fn = getattr(self, "t_" + tool, None)
        if fn is None:
            return fail(f"`{tool}` is not available in this session", "Nothing was done. Carry on with the other tools.")
        if not isinstance(args, dict):
            return fail(f"the arguments of `{tool}` are not a JSON object", "nothing was run.")
        try:
            return fn(args)
        except (TypeError, ValueError, AttributeError) as e:
            return fail(f"`{tool}` could not read its arguments", f"{type(e).__name__}. Nothing was done.")

    def t_read(self, a):
        path = a.get("path")
        if not isinstance(path, str):
            return fail("read needs a path", "call `read` again with `path` set to a file, relative to the session root.")
        rel = self.rel(path)
        if self.is_dir(rel):
            return ok(self.listing(rel), f"`{path}` is a directory, so its listing is below rather than its text. "
                      "Call read again with one of these files.")
        if rel not in self.files:
            d = self.nearest_dir(rel or ".")
            return ok(f"no file at `{path}`\n\n{self.listing(d)}",
                      "Call read again with one of these paths — do not guess a second one.")
        lines = self.files[rel].splitlines()
        total, notes = len(lines), []
        limited = bool(a.get("limit"))
        if a.get("ranges"):
            wins = [(max(1, int(r.get("offset") or 1)), int(r.get("limit") or READ_LINES)) for r in a["ranges"]]
        else:
            off = max(1, int(a.get("offset") or 1))
            if off > total > 0:
                notes.append(f"offset {off} is past the end of {path}, which has {total} line(s); "
                             "the file is shown from line 1 instead")
                off = 1
            wins = [(off, int(a.get("limit") or READ_LINES))]
        body, end, capped = "", 0, False
        for i, (off, lim) in enumerate(wins):
            body += "   …\n" if i else ""
            for n in range(off, min(off + lim - 1, total) + 1):
                row = f"{n:>6}| {lines[n - 1]}\n"
                if body and len((body + row).encode()) > READ_BYTES:
                    capped = True
                    break
                body += row
                self.mark(rel, n, n)
                end = n
            if capped:
                notes.append(f"stopped before line {end + 1}; call read again with offset={end + 1} to continue")
                break
        if not capped and end < total and not limited:
            notes.append(f"showing lines {wins[0][0]}–{end} of {total}; call read again with offset={end + 1} for the rest")
        self.whole[rel] = self.files[rel]
        return ok(body, *notes)

    def t_edit(self, a):
        path = a.get("path")
        if not isinstance(path, str):
            return fail("edit needs a path", "call `edit` again with `path`, `old_string` and `new_string`.")
        rel = self.rel(path)
        if rel not in self.files:
            return fail(f"no file at `{path}`", self.listing(self.nearest_dir(rel or ".")))
        batch = a.get("edits") is not None
        steps = a["edits"] if batch else [a]
        if not isinstance(steps, list):
            return fail("`edits` is not an array", "`edits` is a list of steps; each is `old_string`+`new_string`, or "
                        "`insert_before`/`insert_after`+`new_string`.")
        if not steps:
            return fail("`edits` is empty", "give at least one step, or call `edit` with `old_string` and `new_string`.")
        disk = text = self.files[rel]
        shown, refused, count, first_at = dict(self.shown.get(rel, {})), [], 0, None
        # Where each line of the buffer stands on disk, 0 for a line a step wrote: a refusal names the disk.
        disk_of = list(range(1, len(disk.splitlines()) + 1))
        for n, st in enumerate(steps, 1):
            old, new = st.get("old_string"), st.get("new_string")
            anchor = st.get("insert_before") or st.get("insert_after")
            if not isinstance(new, str) or not (old or anchor):
                return fail(f"step {n} does not say what to change" if batch else "edit needs `old_string` and `new_string`",
                            "Nothing was written.")
            needle = old or anchor
            if not old:
                new = new + anchor if st.get("insert_before") else anchor + new
            hits = text.count(needle)
            if hits == 0:
                return self.no_match(path, text, needle, n, len(steps), batch)
            if hits > 1 and not st.get("replace_all"):
                looked = "\n".join(needle.splitlines()[:3])
                if batch:
                    return fail(f"step {n} of {len(steps)} matches {hits} places", "a step must name one place unless "
                                f"`replace_all` is set. Nothing was written.\n\nlooked for:\n{looked}")
                at = [text[:m.start()].count("\n") + 1 for m in re.finditer(re.escape(needle), text)]
                return fail("see below", f"`old_string` occurs {hits} times in `{path}`, so `edit` cannot tell which one "
                            f"you mean. Nothing was written.\n\nat lines {', '.join(map(str, at[:10]))}")
            if not batch and old == new:
                return fail("`old_string` and `new_string` are identical", f"`{path}` already has exactly that text at "
                            f"line {text[:text.find(old)].count(chr(10)) + 1}. Nothing was written.")
            lines = text.splitlines()
            for m in re.finditer(re.escape(needle), text):
                lo = text[:m.start()].count("\n") + 1
                hi = text[:max(m.start(), m.end() - 1)].count("\n") + 1
                first_at = lo if first_at is None else first_at
                bad = self.uncovered(rel, lines, lo, hi, shown)
                if any(bad):
                    on_disk = tuple([disk_of[k - 1] for k in part if disk_of[k - 1]] for part in bad)
                    span = [d for d in disk_of[lo - 1:hi] if d]
                    refused.append((n, on_disk if any(on_disk) else bad, (lo, hi), (span[0], span[-1]) if span else (lo, hi)))
                    break
            after = text.replace(needle, new)
            count += hits
            shown = self.reseat(shown, text, after)
            f, last_b, last = span_of(text, after)
            disk_of = disk_of[:f - 1] + [0] * (last - f + 1) + disk_of[last_b:]
            al = after.splitlines()
            shown.update({k: al[k - 1] for k in range(max(1, f - CONTEXT), min(last + CONTEXT, len(al)) + 1)})
            text = after
        if refused:
            return self.gate(path, rel, refused, len(steps), batch)
        if text == disk:
            return fail("the batch changed nothing", f"`{path}` is already exactly what those {len(steps)} step(s) would "
                        "make it. Nothing was written.")
        self.files[rel], self.shown[rel], self.whole[rel] = text, shown, text
        self.hits.pop(rel, None)
        f, last_b, last_a = span_of(disk, text)
        lines = text.splitlines()
        lo, hi = max(1, first_at - CONTEXT), min(last_a + CONTEXT, len(lines))
        return ok(f"{path}: {count} replacement(s). lines {f}–{last_a} differ ({last_b - f + 1} line(s) replaced by "
                  f"{last_a - f + 1}); the file is {len(lines)} lines\n\n" + number(lines[lo - 1:hi], lo))

    def gate(self, path, rel, refused, total, batch):
        def call(bad):
            nums = [n for part in bad for n in part]
            return (f'call `read` with {{"path": "{path}", "offset": {min(nums)}, '
                    f'"limit": {max(nums) + 1 - min(nums)}}} and edit again')
        been = self.described(rel)
        been = f"This session has been shown {been} of `{path}`." if been else ""
        if not batch:
            never, moved, hit = bad = refused[0][1]
            body = ""
            if never:
                body += ("an edit may only replace lines `read` (or the `grep` tool's hits) has shown this session, so that "
                         "a write never lands on text the model is remembering rather than reading. Output of `bash` "
                         "(`cat`, `grep -n`, `sed -n`) does not count. ")
            if moved:
                body += ("what was displayed there is no longer what is there, so an edit aimed from what was shown could "
                         "land in the wrong place. ")
            if hit:
                body += ("a search answer showed those lines once, and what is there now is not what that answer showed. ")
            return fail(self.why(path, *bad), body + (been + " " if been else "") + call(bad) + ". Nothing was written.")
        what = ("lines this session has not been shown" if any(b[0] for _, b, *_ in refused)
                else "lines that changed since this session was shown them")
        names = " and ".join(str(n) for n, *_ in refused)
        body = ("A batch is all-or-nothing: no step is applied unless every one of them is allowed. Each refused step's "
                "lines stand as they are on disk now; `read` each range, then try the batch again.")
        for n, bad, inside, named in refused:
            body += f"\n\nstep {n} of {total} is refused: {self.why(path, *bad)}. {call([named])}"
            if inside != named:
                body += (f" ({inside[0]}-{inside[1]} is the numbering inside this batch; {named[0]}-{named[1]} is the file on disk, "
                         "which is what `read` is aimed at)")
        return fail(f"steps {names} of {total} replace {what}", body + (f"\n\n{been}" if been else "") + "\n\nNothing was written.")

    def no_match(self, path, text, needle, n, total, batch):
        looked = "\n".join(needle.splitlines()[:3])
        if batch and total > 1:
            return fail(f"step {n} of {total} found no match", f"after the {n - 1} step(s) before it, `{path}` does not "
                        f"contain it. Nothing was written.\n\nlooked for:\n{looked}")
        if batch:
            return fail(f"`old_string` is not in `{path}`", f"Nothing was written.\n\nlooked for:\n{looked}")
        lines, want = text.splitlines(), needle.split("\n")
        for key, *say in RUNGS:
            keyed, goal = [key(x) for x in lines], [key(x) for x in want]
            at = [i for i in range(len(lines) - len(want) + 1) if any(goal) and keyed[i:i + len(want)] == goal]
            if at:
                return self.close(path, lines, [(i, i + len(want) - 1) for i in at], *say)
        if len(want) > 1 and want[0].strip() and want[-1].strip():
            at = []
            for i, x in enumerate(lines):
                if x.strip() == want[0].strip():
                    j = next((j for j in range(i + 1, len(lines)) if lines[j].strip() == want[-1].strip()), None)
                    if j:
                        at.append((i, j))
            if at:
                return self.close(path, lines, at, *ANCHORS)
        words = sorted((x for x in want[0].split() if len(x) >= 3), key=len, reverse=True)
        words += sorted((x for w in words for x in re.split(r"[\W_]", w) if len(x) >= 4), key=len, reverse=True)
        hits = next((h for h in ([i for i, x in enumerate(lines) if w in x] for w in words) if h), [])
        if hits:
            body = (f"nothing in `{path}` matches that text, even allowing for whitespace, indentation or case.\nthe most "
                    "distinctive part of your first line does occur, here:\n")
            body += "".join(f"{i + 1:>6}| {lines[i]}\n" for i in hits[:10])
            body += f"  … and {len(hits) - 10} more\n" if len(hits) > 10 else ""
        else:
            body = (f"nothing in `{path}` matches that text, and no part of your first line occurs anywhere in it either. "
                    f"`{path}` is {len(lines)} line(s) long; its first lines are:\n" + number(lines[:20], 1))
        return fail(f"`old_string` is not in `{path}`", body + "\nnothing was written. Call `read` on this path and copy the "
                    "text you want to change out of what it returns.")

    @staticmethod
    def close(path, lines, spans, differs, headline, advice):
        body = (f"`old_string` is not in `{path}` byte for byte. {len(spans)} place(s) match under a relaxed comparison: "
                f"{headline}. To fix it, {advice}.\n\n")
        for i, j in spans[:10]:
            body += f"lines {i + 1}–{j + 1} of {len(lines)}:\n"
            for k in range(max(0, i - CONTEXT), min(j + CONTEXT, len(lines) - 1) + 1):
                body += f"{'>' if i <= k <= j else ' '}{k + 1:>5}| {lines[k]}\n"
            body += "\n"
        return fail(f"`old_string` is not in `{path}` exactly; at {len(spans)} place(s), {differs}", body +
                    "\nnothing was written: a match that is only close is not the text you asked for, and applying it would "
                    "change bytes you did not name. Copy the text above into `old_string` and call `edit` again.")

    def t_write(self, a):
        path, content = a.get("path"), a.get("content")
        if not isinstance(path, str) or not isinstance(content, str):
            return fail("write needs `path` and `content`", "Nothing was written.")
        rel = self.rel(path)
        if rel is None:
            return fail(f"`{path}` is outside this session's root", "Give a path relative to it.")
        n = len(content.splitlines())
        if rel not in self.files:
            self.files[rel] = content
            self.whole[rel] = content
            self.mark(rel, 1, n)
            return ok(f"created `{path}`: {len(content.encode())} bytes, {n} line(s).\n")
        now, seen = self.files[rel], self.whole.get(rel)
        if seen is not None and seen != now:
            self.whole[rel] = now
            self.shown[rel] = {}
            self.mark(rel, 1, len(now.splitlines()))
            return fail(f"`{path}` changed since this session read it",
                        f"it was {len(seen.encode())} bytes when it was read and is {len(now.encode())} bytes now, so "
                        "somebody else has written to it, and overwriting it would discard their change without either of "
                        "you seeing it. The current contents are below and are now recorded as read.\n\n"
                        + number(now.splitlines(), 1), "nothing was written.")
        if content == now:
            return ok(f"`{path}` already has exactly that content; the file was not touched.\n")
        f, last_b, last_a = span_of(now, content)
        self.files[rel] = self.whole[rel] = content
        self.shown[rel] = {}
        self.mark(rel, 1, n)
        return ok(f"`{path}` rewritten. lines {f}–{last_a} differ ({last_b - f + 1} line(s) replaced by {last_a - f + 1}); "
                  f"the file is {n} lines\n")

    def t_grep(self, a):
        pat, base = a.get("pattern"), self.rel(a.get("path") or ".")
        try:
            rx = re.compile(pat, re.I if a.get("ignore_case") else 0)
        except re.error as e:
            return fail(f"`{pat}` is not a pattern", str(e))
        out, k = [], 0
        ctx = min(int(a.get("context") or 0), 20)
        for f in sorted(self.files):
            if base != "." and f != base and not f.startswith(str(base) + "/"):
                continue
            if a.get("glob") and not fnmatch.fnmatch(f, a["glob"]) and not fnmatch.fnmatch(posixpath.basename(f), a["glob"]):
                continue
            lines = self.files[f].splitlines()
            hits = [i for i, t in enumerate(lines) if rx.search(t)]
            k += len(hits)
            for i in hits[:60]:
                for j in range(max(0, i - ctx), min(len(lines), i + ctx + 1)):
                    out.append(f"{f}:{j + 1}: {lines[j]}")
                    if self.shown.setdefault(f, {}).get(j + 1) != lines[j]:
                        self.shown[f][j + 1] = lines[j]
                        self.hits.setdefault(f, set()).add(j + 1)
        out = list(dict.fromkeys(out))[:200]
        return ok(f"{k} match(es) under `{a.get('path') or '.'}`:\n" + "".join(x + "\n" for x in out))

    def t_glob(self, a):
        pat = a.get("pattern", "*")
        names = {pat, pat.replace("**/", "")}
        got = [f for f in sorted(self.files) if any(fnmatch.fnmatch(f, p) for p in names)]
        return ok(f"{len(got)} path(s) match `{pat}`:\n" + "".join(f"{f} ({size(len(self.files[f].encode()))})\n" for f in got[:200]))

    # -- the board ------------------------------------------------------------------------------
    def board_text(self):
        mark = {"pending": " ", "in_progress": "~", "completed": "x"}
        rows = "".join(f"  {i}. [{mark[s]}] {c}  — yours\n" for i, (c, s, _) in enumerate(self.board, 1))
        done, prog = (sum(s == k for _, s, _ in self.board) for k in ("completed", "in_progress"))
        tail = f"{len(self.board) - done} open, 0 waiting, {done} done" + (f", {prog} in progress" if prog else "")
        return rows + tail + "\n"

    def t_todo_read(self, a):
        return ok(self.board_text())

    def t_todo_write(self, a):
        top = ("todos", "update", "operator", "target", "wait_on", "task_done")
        for k in a:
            if k not in top:
                return fail(f"`{k}` is not an argument of `todo_write`", "nothing was written. The arguments are `todos` (the "
                            "whole list), `update` (one of YOUR rows, quoted), `operator` (one of the OPERATOR's rows, quoted), "
                            "`target` (a child's board), `wait_on` (rows already on the board, quoted, that wait on another "
                            "row, a `job`, a `child`, a `monitor`, the `operator`'s answer, another session's answer through "
                            "`ask`, a row on another board through `todo`, a merge-queue row through `queue`, an `external` thing "
                            "you name, a `pid`, or `detach: true` to take the waits off) and `task_done` (the background tasks of "
                            "a seat's own that ended, by id).")
        if not any(a.get(k) for k in top):
            return fail("this call names no rows — `todo_read` shows the board; to retire a row, mark it done",
                        "nothing was written: `todo_read` shows the board as it stands. `todos` is the whole list, `update` "
                        "moves one of YOUR rows by quoting it, `operator` moves one of the operator's. Send one of the three — "
                        "and to retire a row, mark it `completed` rather than leaving it out.")
        board, dropped = [list(r) for r in self.board], ""
        for field, allowed in (("todos", ("content", "status", "needs", "wait_on")), ("update", ("content", "status"))):
            rows = a.get(field) or []
            if not isinstance(rows, list):
                return fail(f"`{field}` needs to be a list of `{{content, status}}`", f"send `{field}` as a list.")
            good, bad = [], []
            for i, r in enumerate(rows, 1):
                said = self.bad_row(field, i, r, allowed)
                if said and field == "update":
                    return fail(*said)
                (bad if said else good).append(said or r)
            if bad:
                # A `todos` list lands in part: the good rows are written and the bad ones named.
                dropped = (f"\n{len(bad)} of your `todos` entries were refused, and none of them was written: "
                           + "; ".join(x[0] for x in bad) + ". The rows that landed are above; fix these and send them again.")
                if not good:
                    return fail(f"every one of your {len(bad)} `todos` entries was refused: {bad[0][0]}", dropped)
            if field == "todos" and good:
                board = [[r["content"], r["status"], [str(x) for x in (r.get("needs") or [])]
                          + ([json.dumps(r["wait_on"])] if r.get("wait_on") else [])] for r in good]
            for r in rows if field == "update" else []:
                at = next((b for b in board if b[0] == r["content"]), None)
                if at is None:
                    return fail(f"no row of yours says `{r['content']}`", "nothing was written. Quote `content` exactly as the "
                                "board shows it:\n" + self.board_text())
                at[1] = r["status"]
        waits = a.get("wait_on") or []
        kinds = ("row", "child", "job", "monitor", "operator", "external", "pid", "todo", "queue", "ask", "detach")
        for i, w in enumerate(waits, 1):
            at = next((b for b in board if b[0] == w.get("content")), None)
            if at is None:
                return fail(f"wait_on entry {i} names no row on this board", "nothing was written. Quote `content` exactly.")
            named = [k for k in w if k != "content"]
            if any(k not in kinds for k in named):
                return fail(f"wait_on entry {i} has an unknown field `{next(k for k in named if k not in kinds)}`", "nothing was written.")
            if len(named) != 1:
                return fail(f"wait_on entry {i} names {len(named)} of " + ", ".join(f"`{k}`" for k in kinds) + " - one", "nothing was written.")
            at[2] = at[2] + [json.dumps(w[named[0]])]
        self.board = board
        return ok(self.board_text() + dropped)

    @staticmethod
    def bad_row(field, i, r, allowed):
        pre = "entry" if field == "todos" else "update entry"
        if not isinstance(r, dict) or not isinstance(r.get("content"), str) or not r["content"].strip():
            return f"{pre} {i} has no content", "every entry needs `content` (what the step is) and `status`."
        for k in r:
            if k not in allowed:
                return (f"{pre} {i} has an unknown field `{k}`",
                        "a `todos` entry has `content`, `status` and an optional `needs` — an unknown field is refused rather "
                        "than ignored." if field == "todos" else
                        "a `update` entry has `content` and `status` — nothing else. The words are the name and the status is "
                        "the only thing that moves: a row is never added or removed by this field.")
        if r.get("status") not in STATUSES:
            return (f"{pre} {i} has status `{r['status']}`" if r.get("status") else f"{pre} {i} has no status",
                    "`status` is one of: pending, in_progress, completed.")
        return None

    # -- notes ----------------------------------------------------------------------------------
    def note_path(self, name):
        return f"/home/dev/.local/share/letibot/notes/project-5f1c02ab77de/{name}.md"

    def note_size(self, name):
        n = self.notes[name]
        return len(f"<!-- abstract: {n['abstract']} -->\n\n{n['text']}\n".encode())

    def t_notes(self, a):
        act, name, text = a.get("action"), a.get("name"), a.get("text")
        if act in (None, "list"):
            return ok("the standing notes the harness reads, in prompt order:\n\n"
                      + "".join(f"- {self.note_path(n)}\n" for n in self.notes))
        if act == "read":
            if name not in self.notes:
                return fail(f"no note named `{name}`", "The notes are: " + ", ".join(self.notes))
            n = self.notes[name]
            return ok(f"### {self.note_path(name)}\n\n<!-- abstract: {n['abstract']} -->\n\n{n['text']}\n")
        if act not in ("add", "append", "replace"):
            return fail(f"`{act}` is not an action of `notes` here", "Use add, append, replace, read or list.")
        if not name or not isinstance(text, str) or not text.strip():
            return fail("notes needs a `name` and `text`", "Nothing was written.")
        have = self.notes.get(name)
        if act == "add" and have:
            return fail(f"a note named `{name}` already exists", f"it is {self.note_path(name)} — {self.note_size(name)} B, last written under a minute "
                        'ago. Nothing was written. Append to it with `action` = "append", or rewrite it deliberately with '
                        '`action` = "replace", which reports what it replaced.')
        if act != "add" and not have:
            return fail(f"no note named `{name}`", "Nothing was written. The notes are: " + ", ".join(self.notes))
        near = self.near.get(name)
        if near and name not in self.claimed and not (a.get("distinct_from") and a.get("distinct")):
            return fail(f"`{name}` would be a near-copy of `{self.note_path(near)}`", NEAR_BODY.replace("{other}", near))
        if near:
            self.claimed.add(name)
        old = have or {"abstract": "", "text": ""}
        self.notes[name] = {"abstract": a.get("abstract") or old["abstract"],
                            "text": old["text"] + "\n" + text if act == "append" else text}
        verb = {"add": "created", "append": "appended to", "replace": "replaced"}[act]
        return ok(f"{verb} `{self.note_path(name)}`: {self.note_size(name)} B.\nThe index will show your abstract: {self.notes[name]['abstract']}\n\n"
                  "The harness reads notes into the prompt at session open and at every base rebuild (a compaction counts).\n")

    # -- the shell --------------------------------------------------------------------------------
    def t_bash(self, a):
        cmd, cwd = a.get("command"), a.get("cwd") or "."
        if not isinstance(cmd, str) or not cmd.strip():
            return fail("bash needs a `command`", "nothing was run.")
        rel = self.rel(cwd)
        if not self.is_dir(rel):
            near = self.nearest_dir(rel or ".")
            shown = posixpath.normpath(posixpath.join(self.root, near)) if cwd.startswith("/") else near
            return fail(f"no directory at `{cwd}`, so nothing was run", shown + self.listing(near)[len(near):],
                        f"`{cwd}` does not exist. The listing of `{shown}` is below; run under one of these, or drop `cwd` to "
                        "run at the workspace root.")
        code, out = self.shell(cmd, rel)
        if code:
            out += f"\n[exit {code}] the command ran and exited non-zero. That is the command's answer, not a harness failure."
        return Reply(out or "(no output)", True, None if code == 0 else f"exit {code}")

    def shell(self, cmd, rel, timeout=20):
        """One model-written command over a scratch copy of the files: no network, no host paths but /usr."""
        tmp = tempfile.mkdtemp(prefix="lora-ab-")
        try:
            for f, t in self.files.items():
                p = os.path.join(tmp, f)
                os.makedirs(os.path.dirname(p), exist_ok=True)
                with open(p, "w", encoding="utf-8") as h:
                    h.write(t)
            argv = ["bwrap", "--unshare-all", "--die-with-parent", "--new-session", "--clearenv",
                    "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib",
                    "--symlink", "usr/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
                    "--bind", tmp, self.root, "--chdir", posixpath.normpath(posixpath.join(self.root, rel)),
                    "--setenv", "PATH", "/usr/bin", "--setenv", "HOME", "/home/dev", "--setenv", "LANG", "C.UTF-8",
                    "--setenv", "PYTHONDONTWRITEBYTECODE", "1",
                    "prlimit", "--nproc=256", "--fsize=16777216", "--as=2147483648", "bash", "-c", cmd]
            try:
                p = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                   timeout=timeout, check=False)
                code, out = p.returncode, p.stdout.decode("utf-8", "replace")
            except subprocess.TimeoutExpired:
                return 124, f"killed after {timeout} s"
            files = {}
            for d, dirs, names in os.walk(tmp):
                dirs[:] = [x for x in dirs if x != ".git" and not os.path.islink(os.path.join(d, x))]
                for n in names:
                    p = os.path.join(d, n)
                    # A link the command made could point at a host file: it is not followed.
                    if os.path.islink(p) or not os.path.isfile(p):
                        continue
                    with open(p, encoding="utf-8", errors="replace") as h:
                        files[os.path.relpath(p, tmp)] = h.read()
            self.files = files
            return code, out[:20000]
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


COPY = "copy the text below"
RUNGS = (
    (str.rstrip, "the trailing whitespace differs", "identical except for trailing whitespace",
     COPY + ", trailing spaces and all, rather than retyping it"),
    (str.lstrip, "the indentation differs", "identical except for how far the block is indented", COPY + " with its leading whitespace"),
    (lambda s: " ".join(s.split()), "the whitespace inside the lines differs", "identical except for whitespace inside the lines — "
     "a tab where you have spaces, or a different number of them", "a run of spaces and a tab are different bytes, so " + COPY),
    (str.lower, "the letter case differs", "identical except for letter case", COPY),
)
ANCHORS = ("only the first and last lines matched", "only the first and the last line match, and what is between them is not what "
           "you expected", "read what is between them before editing it")

NEAR_BODY = """Nothing was written. The note that exists is the one to grow, and this is the call that does it: `action` = "append", `name` = "{other}", `text` = what this one adds - `{"action": "append", "name": "{other}", "text": "..."}`. Or rewrite it deliberately (`action` = "replace").

The corpus is curated: a note in it is one somebody decided was worth keeping, so a near-copy makes the index worse for every reader of it. The score reads a note's shape — its name, its abstract, its headings — and not what its body says, so a log filed per run under the same template as the run before reads as a copy of it whatever the two runs did differently. If this is a different thing, say so and it is written: `distinct_from` = "{other}" and `distinct` = one line on what makes this one different — another run, another question, a decision that changed. The claim goes into the notes commit beside the pair; the same call without it is refused again, and a claim that only says "different" is the copy this refused. Or say what distinguishes it in the abstract and the headings — those are the fields the score reads, though a reworded copy is still a copy. The nearest note is the one named above; `notes` action="read" opens it."""
