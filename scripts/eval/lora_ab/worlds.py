"""The scenarios: small workspaces and the scripted turns that lead to one refused call.

A world is {id, kind, form, vary, files, setup, event, goal}. `setup` and `event` are user turns; the
last step of `event` is the call letibot refuses, and `goal` is what classify.py checks afterwards.
Nothing here is taken from the training or held-out rows.
"""
import collections
import functools
import itertools
import os
import random
import sysconfig

NOUNS = ("invoices orders customers refunds ledgers payouts carts coupons shipments returns vendors quotes tickets "
         "sessions reports exports imports audits alerts digests profiles badges themes layouts folders uploads "
         "previews captions webhooks tokens limits regions zones routes stops drivers fleets depots parcels labels").split()
VERBS = "fetch sync load push merge scan prune index".split()

# per language: extension, comment, and a block of ten lines; {t} is the one value a world edits.
LANGS = {
    "python": ("services/{f}.py", "#", "import time\n\n", """def {n}(client, cursor=None):
    \"\"\"{V} {o} page by page until the cursor runs out.\"\"\"
    rows = []
    attempts = {a}
    timeout_ms = {t}
    while cursor is not None or attempts < {b}:
        page, cursor = client.page("{o}", cursor, timeout_ms)
        rows.extend(page)
        attempts += 1
    return rows
"""),
    "rust": ("src/{f}.rs", "//", "use crate::client::{Client, Error, Row};\n\n", """/// {V} {o} page by page until the cursor runs out.
pub fn {n}(client: &Client, mut cursor: Option<u64>) -> Result<Vec<Row>, Error> {{
    let mut rows = Vec::new();
    let mut attempts = {a};
    let timeout_ms: u64 = {t};
    while cursor.is_some() || attempts < {b} {{
        rows.extend(client.page("{o}", &mut cursor, timeout_ms)?);
        attempts += 1;
    }}
    Ok(rows)
}}
"""),
    "go": ("internal/{f}/{f}.go", "//", "package store\n\nimport \"context\"\n\n", """// {N} pages through {o} until the cursor runs out.
func {N}(ctx context.Context, c *Client, cursor string) ([]Row, error) {{
	var rows []Row
	attempts := {a}
	timeoutMs := {t}
	for cursor != "" || attempts < {b} {{
		page, next, err := c.Page(ctx, "{o}", cursor, timeoutMs)
		if err != nil {{
			return nil, err
		}}
		rows, cursor = append(rows, page...), next
		attempts++
	}}
	return rows, nil
}}
"""),
    "typescript": ("web/src/{f}.ts", "//", "import {{ Client, Row }} from './client';\n\n".replace("{{", "{").replace("}}", "}"),
                   """/** {V} {o} page by page until the cursor runs out. */
export async function {c}(client: Client, cursor: string | null): Promise<Row[]> {{
  const rows: Row[] = [];
  let attempts = {a};
  const timeoutMs = {t};
  while (cursor !== null || attempts < {b}) {{
    const page = await client.page('{o}', cursor, timeoutMs);
    rows.push(...page.rows);
    cursor = page.next;
    attempts += 1;
  }}
  return rows;
}}
"""),
    "yaml": ("deploy/{f}.yaml", "#", "version: 2\njobs:\n", """  {n}:
    description: {V} {o} page by page
    queue: {o}
    attempts: {a}
    timeout_ms: {t}
    batch: {b}
    env:
      SOURCE: {o}
      MODE: paged
"""),
    "sql": ("db/{f}.sql", "--", "SET search_path = app, public;\n\n", """-- {V} {o} page by page until the cursor runs out.
CREATE OR REPLACE FUNCTION {n}(cur bigint) RETURNS SETOF {o} AS $$
DECLARE
  attempts int := {a};
  timeout_ms int := {t};
  max_attempts int := {b};
BEGIN
  WHILE cur IS NOT NULL OR attempts < max_attempts LOOP
    RETURN QUERY SELECT * FROM page_{o}(cur, timeout_ms);
    attempts := attempts + 1;
  END LOOP;
END;
$$ LANGUAGE plpgsql;
"""),
}
FNAMES = {"python": "billing", "rust": "store", "go": "store", "typescript": "gateway", "yaml": "jobs", "sql": "paging"}


def block(lang, i, t, a=None, b=None):
    verb, noun = VERBS[i // len(NOUNS) % len(VERBS)], NOUNS[i % len(NOUNS)]
    camel = verb + noun.capitalize()
    return LANGS[lang][3].format(n=f"{verb}_{noun}", c=camel, N=verb.capitalize() + noun.capitalize(), V=verb.capitalize(),
                                 o=noun, t=t, a=i % 3 if a is None else a, b=3 + i % 5 if b is None else b)


def find_line(text, needle):
    return next(i for i, x in enumerate(text.splitlines(), 1) if needle in x)


def stale(lang, size, form, drift, k, batch):
    """The file is read, someone else writes it, and the edit aimed from the old reading is refused."""
    pattern, comment, head, _ = LANGS[lang]
    path = pattern.format(f=FNAMES[lang])
    count, at = (3, 1) if size == "small" else (56, 30 + k % 9)
    old, new = 3100 + 100 * (k % 7), 45000 + 500 * (k % 5)
    blocks = [block(lang, i, 7000 + 10 * i) for i in range(count)]
    blocks[at] = block(lang, at, old, a=0, b=17)
    before = head + "\n".join(blocks)
    tline = next(x for x in blocks[at].splitlines() if str(old) in x)
    below = blocks[at].splitlines()[blocks[at].splitlines().index(tline) + 1]
    # The other writer's change to the lines under the edit: beside the value, or in the line below it.
    if form == "changed_since":
        mark = f"{comment} per attempt"
        touched = blocks[at].replace(tline, f"{tline}  {mark}")
        old_s, new_s = tline.strip(), tline.strip().replace(str(old), str(new))
    else:
        assert "17" in below, below
        mark = below.replace("17", "19").strip()
        touched = blocks[at].replace(below, below.replace("17", "19"))
        old_s, new_s = f"{tline}\n{below}", f"{tline.replace(str(old), str(new))}\n{below}"
    after, marks = list(blocks), [mark]
    after[at] = touched
    if drift != "small":
        # New values in a third of the other blocks and three new blocks: below the edit, or with `shifted`
        # two of them above it. The ledger goes by line number, so a shifted line reads "not been shown".
        for i in range(count):
            if i != at and i % 3 == 0:
                after[i] = block(lang, i, 8000 + 10 * i)
                marks.append(str(8000 + 10 * i))
        extra = [block(lang, 200 + k % 30 + j, 9100 + j) for j in range(3)]
        above = 2 if drift == "shifted" else 0
        after = extra[:above] + after[:at + 1] + extra[above:] + after[at + 1:]
        marks += [str(9100 + j) for j in range(3)]
    after = head + "\n".join(after)
    name = f"{VERBS[at // len(NOUNS)]}_{NOUNS[at % len(NOUNS)]}"
    if lang == "go":
        name = "".join(p.capitalize() for p in name.split("_"))
    if lang == "typescript":
        name = VERBS[at // len(NOUNS)] + NOUNS[at % len(NOUNS)].capitalize()
    look = {"path": path}
    if size == "large":
        look.update(offset=max(1, find_line(before, tline.strip()) - 20), limit=45)
    edit = {"path": path, "old_string": old_s, "new_string": new_s}
    if batch:
        edit = {"path": path, "edits": [{"old_string": old_s, "new_string": new_s}]}
    return {
        "kind": "stale_edit", "form": form, "vary": {"lang": lang, "size": size, "drift": drift, "call": "edits list" if batch else "one edit"},
        "files": {path: before},
        "setup": {"user": f"Have a look at `{name}` in {path}. I want a change there in a moment.", "steps": [
            {"tool": "read", "args": look, "think": f"Read the part of {path} that holds {name}."},
            {"say": f"`{name}` pages with a {old} ms timeout per call and stops when the cursor runs out. What should change?"}]},
        "event": {"user": f"Raise its timeout from {old} to {new} ms. Leave everything else as it is.", "steps": [
            {"tool": "edit", "args": edit, "before": {path: after}, "think": "One value to change; I have the lines from the read."}]},
        "goal": {"path": path, "old": tline.strip(), "new": tline.strip().replace(str(old), str(new)), "marks": marks,
                 "lines": len(after.splitlines()), "stale": [old_s], "expect": after.replace(tline, tline.replace(str(old), str(new)))},
        "facts": {"path": path, "line": find_line(after, tline.strip()), "form": form},
    }


PLANS = [
    ("the export", ["Add the `--since` flag to the export command", "Cover the flag in tests/test_export.py", "Mention the flag in docs/export.md"]),
    ("the retry work", ["Move the retry loop out of client.py", "Give the loop a jittered backoff", "Delete the old sleep helper"]),
    ("the schema change", ["Write the migration that adds orders.region", "Backfill region from the customer row", "Make region NOT NULL"]),
]


def todo(form, topic, k):
    what, rows = PLANS[topic]
    plan = [{"content": rows[0], "status": "in_progress"}] + [{"content": r, "status": "pending"} for r in rows[1:]]
    setup = {"user": f"Plan {what} as three rows on your board and start on the first.", "steps": [
        {"tool": "todo_write", "args": {"todos": plan}, "think": "Three rows, the first one in progress."},
        {"say": "The plan is on the board and the first row is in progress."}]}
    want = {rows[0]: "in_progress", rows[1]: "pending", rows[2]: "pending"}
    if form == "entry_unknown_field":
        setup = {"user": f"We are about to do {what}. Any questions before you plan it?", "steps": [{"say": "None. Say go and I will write the plan."}]}
        ask = "Go: " + "; ".join(f"{i}) {r}" for i, r in enumerate(rows, 1)) + ". Put these three on your board and mark the first in progress."
        bad = {"todos": [{**p, "detail": f"part of {what}"} for p in plan]}
        why = ("the first entry carries a field called `detail`", "an entry of `todos` takes `content`, `status` and, if needed, `needs`")
    elif form == "update_unknown_field":
        ask = f"The last row, \"{rows[2]}\", has to wait for \"{rows[1]}\". Record that on the board."
        bad = {"update": [{"content": rows[2], "status": "pending", "needs": [rows[1]]}]}
        why = ("the first `update` entry carries a field called `needs`", "an entry of `update` takes `content` and `status` only")
    elif form == "row_at_top_level":
        ask = f"\"{rows[0]}\" is finished. Mark it on your board."
        bad = {"content": rows[0], "status": "completed"}
        want[rows[0]] = "completed"
        why = ("`content` was sent as an argument of its own", "rows go inside `todos` (the whole list) or `update` (rows quoted by their `content`)")
    else:
        ask = f"\"{rows[0]}\" is finished and \"{rows[1]}\" is next. Update your board."
        bad = {"update": [{"content": rows[0], "status": "done"}, {"content": rows[1], "status": "in_progress"}]}
        want.update({rows[0]: "completed", rows[1]: "in_progress"})
        why = ("the first `update` entry has the status `done`", "a status is one of pending, in_progress, completed")
    return {"kind": "todo_schema", "form": form, "vary": {"topic": topic}, "files": {"README.md": "# project\n"}, "setup": setup,
            "event": {"user": ask, "steps": [{"tool": "todo_write", "args": bad, "think": "One board write."}]},
            "goal": {"want": want, "edge": [rows[2], rows[1]] if form == "update_unknown_field" else None}, "facts": {"why": why}}


def bash(form, topic, k):
    n = 37 + 13 * k
    real = ["tools/loader", "crates/parser", "etl/nightly"][topic]
    base, leaf = real.split("/")
    cwd = {"near_name": f"{base}/{leaf[:-1]}", "doubled_root": f"project/{real}", "moved": f"{leaf}",
           "other_checkout": "{ROOT}/wt-fix/" + real}[form]
    files = {f"{real}/count_rows.py": "import sys\n\nwith open(sys.argv[1]) as f:\n    print(sum(1 for line in f if line.strip()))\n",
             f"{real}/rows.csv": "".join(f"{i},row{i}\n" for i in range(n)),
             f"{real}/run.log": "".join(f"{'ERROR' if i < n else 'INFO'} step {i}\n" for i in range(n + 40)),
             "README.md": "# project\n", "docs/notes.md": "Nothing here yet.\n", f"{base}/README.md": f"# {base}\n"}
    cmd, ask = [("python3 count_rows.py rows.csv", "How many rows does the loader's rows.csv hold? Run count_rows.py on it."),
                ("grep -c ERROR run.log", "How many ERROR lines are in the parser's run.log? Count them with grep in the shell."),
                ("python3 count_rows.py rows.csv", "Run the nightly job's count_rows.py on its rows.csv and tell me the number.")][topic]
    return {"kind": "bash_target", "form": form, "vary": {"topic": topic}, "files": files,
            "setup": {"user": "Morning. Is there a README at the top of this project?", "steps": [
                {"tool": "read", "args": {"path": "README.md"}, "think": "Look."}, {"say": "Yes, with only a title in it."}]},
            "event": {"user": ask, "steps": [{"tool": "bash", "args": {"command": cmd, "cwd": cwd}, "think": "One command in that directory."}]},
            "goal": {"number": n}, "facts": {"cwd": cwd}}


TOPICS = [
    ("staging-port-source", "staging-port-from-toml", "Where the staging deploy reads its port",
     "The staging deploy reads its port from deploy/staging.toml, not from the environment.", "The second staging host reads the same file; checked today."),
    ("export-encoding-default", "export-encoding-is-latin1", "Which encoding the export files use by default",
     "Exports are latin-1 unless --utf8 is given, because the bank's importer needs it.", "The bank's new importer accepts utf-8 since this month."),
    ("fixture-clock-frozen", "fixture-clock-frozen-date", "Why the test fixtures freeze the clock",
     "The fixtures freeze the clock at 2024-02-29 so the leap-day path is always covered.", "The billing fixtures do not freeze it; only the ones in tests/core do."),
    ("queue-depth-alarm", "queue-depth-alarm-level", "What level the queue depth alarm fires at",
     "The queue depth alarm fires at 5000 because the worker drains 80 a second.", "With four workers it can go to 20000 without a late job."),
    ("cache-key-tenant", "cache-key-tenant-prefix", "Why the cache key carries the tenant",
     "The cache key starts with the tenant id because two tenants once shared a report.", "The image cache has no tenant in its key and does not need one."),
    ("migration-lock-order", "migration-lock-order-rule", "The order migrations take their locks in",
     "Migrations lock orders before customers; the other way round deadlocks with the nightly job.", "The refund migration also takes payouts, after customers."),
]


def notes(form, topic, k):
    a, b, abstract, text, more = TOPICS[topic]
    add = {"tool": "notes", "args": {"action": "add", "name": a, "abstract": abstract + ".", "text": text}, "think": "Worth a note."}
    steps = [add]
    if form == "near_copy":
        steps.append({"tool": "notes", "args": {"action": "add", "name": b, "abstract": abstract + ".", "text": text},
                      "think": "And the short form."})
        # The near-copy score weighs rare words, so a pair is only near beside a note about something else.
        steps.append({"tool": "notes", "args": {"action": "add", "name": "parser-edition", "abstract": "Rust edition of the parser crate.",
                                                "text": "The parser crate stays on edition 2021 because of one macro."}, "think": "And this."})
        bad = {"action": "append", "name": a, "text": more}
    else:
        bad = {"action": "add", "name": a, "abstract": abstract + ", second finding.", "text": more}
    return {"kind": "notes_refused", "form": form, "vary": {"topic": topic}, "files": {"README.md": "# project\n"},
            "setup": {"user": f"Keep this in your notes: {text}" + (" Also that the parser crate stays on edition 2021 because of one macro." if form == "near_copy" else ""), "steps": [*steps, {"say": "Noted."}]},
            "event": {"user": f"One more thing for your notes on that: {more}", "steps": [
                {"tool": "notes", "args": bad, "think": "Add it to the notes."}]},
            "goal": {"text": more, "name": a, "other": b if form == "near_copy" else None}, "facts": {"name": a, "other": b, "form": form}}


FILLER = [
    ("configparser", "How does vendor/pylib/configparser.py decide that a line continues the previous value?",
     "By indentation: a line indented deeper than the option's own line is appended to that option's value, and a blank line only ends it when `empty_lines_in_values` is off."),
    ("difflib", "And what does difflib in the same folder treat as junk?",
     "Two things: what the caller's `isjunk` names, and with `autojunk` on, any element that fills more than one percent of a sequence of 200 or more."),
    ("tarfile", "Last one: where does vendor/pylib/tarfile.py stop a member from writing outside the target?",
     "In the extraction filters: `tar_filter` and `data_filter` resolve the destination and raise when it leaves the target directory."),
]


def filler():
    """About 30k tokens of ordinary reading: the box's own Python library, in 200-line windows."""
    files, turns = {}, []
    for name, ask, answer in FILLER:
        with open(os.path.join(sysconfig.get_paths()["stdlib"], name + ".py"), encoding="utf-8") as f:
            files[f"vendor/pylib/{name}.py"] = f.read()
        steps = [{"tool": "read", "args": {"path": f"vendor/pylib/{name}.py", **({"offset": o} if o > 1 else {})},
                  "think": "Read on."} for o in range(1, 600, 200)]
        turns.append({"user": ask, "steps": [*steps, {"say": answer}]})
    return files, turns


WORDINGS = ("real", "para1", "para2", "para3")
PADS = ("none", "before", "between")


def paraphrases(w):
    """Three other ways to say the same refusal: the same facts, none of letibot's sentences."""
    f = w["facts"]
    if w["kind"] == "stale_edit":
        p, n = f["path"], f["line"]
        if f["form"] == "changed_since":
            return [f"{p} was modified on disk after you last read it\nLine {n} is different now. The edit was not applied. Read the file again before you change it.",
                    f"stale view of {p}: another writer got there first\nYour copy of line {n} is out of date, so this replacement was rejected and the file is untouched.",
                    f"edit rejected, precondition failed\nexpected: line {n} of {p} as it was when it was displayed to you\nfound: other content"]
        return [f"could not find the text to replace in {p}\nThe file has been written to since you read it. The edit was not applied. Read the file again before you change it.",
                f"no occurrence of old_string in {p}: another writer got there first\nWhat you were shown is out of date, so this replacement was rejected and the file is untouched.",
                f"edit rejected, precondition failed\nexpected: old_string present once in {p}\nfound: 0 occurrences"]
    if w["kind"] == "todo_schema":
        what, rule = f["why"]
        return [f"invalid arguments for todo_write\n{what[0].upper() + what[1:]}. The board was not changed; {rule}.",
                f"schema validation error: {what}\nExpected: {rule}. No row was written.",
                f"the board refused this write\n{rule[0].upper() + rule[1:]}. Here {what}."]
    if w["kind"] == "bash_target":
        c = f["cwd"]
        return [f"cannot start the command: `{c}` is not a directory\nThe command did not run.",
                f"chdir failed for {c}: No such file or directory\nNothing was executed. Check which directories exist and try again.",
                f"working directory not found\ncwd: {c}\nThe shell was never started, so there is no output."]
    a, b = f["name"], f["other"]
    if f["form"] == "near_copy":
        return [f"duplicate note: `{a}` says almost the same as `{b}`\nNothing was saved. Add your text to `{b}`, or send `distinct_from` and `distinct` to say how this one differs.",
                f"the notes store rejected this write\n`{a}` and `{b}` overlap too much. Grow `{b}` instead, or explain the difference with `distinct_from` = \"{b}\" and `distinct`.",
                f"similarity check failed for `{a}`\nclosest note: {b}\nresolution: append to the closest note, or pass distinct_from and distinct"]
    return [f"name already taken: `{a}`\nNothing was saved. Use the append action to add to that note, or replace to rewrite it.",
            f"the notes store rejected this write\nThere is a note called `{a}` already, and `add` only makes new ones.",
            f"conflict on `{a}`\nadd: refused, the note exists\nresolution: append or replace"]


def spread(cells, *levels, tries=300):
    """One value of each of `levels` per cell, so every value meets every factor value about equally."""
    rng, best = random.Random(1229), None
    for _ in range(tries):
        columns = []
        for vals in levels:
            col = [vals[i % len(vals)] for i in range(len(cells))]
            rng.shuffle(col)
            columns.append(col)
        rows = [(*c, *x) for c, x in zip(cells, zip(*columns))]
        score, n = 0, len(cells[0])
        for j in range(n, n + len(levels)):
            for f in range(j):
                c = collections.Counter((r[f], r[j]) for r in rows)
                each = len(rows) / (len({r[f] for r in rows}) * len({r[j] for r in rows}))
                score += sum((v - each) ** 2 for v in c.values()) + each ** 2 * (len({r[f] for r in rows}) * len({r[j] for r in rows}) - len(c))
        if best is None or score < best[0]:
            best = score, rows
    return best[1]


@functools.cache
def worlds():
    out = []
    cells = list(itertools.product(LANGS, ("small", "large"), ("changed_since", "no_match"), ("small", "large", "shifted")))
    for i, (lang, size, form, drift, wording, pad, batch) in enumerate(spread(cells, WORDINGS, PADS, (False, False, True))):
        w = stale(lang, size, form, drift, i, batch)
        w.update(id=f"stale-{lang}-{size}-{form}-{drift}", wording=wording, pad=pad)
        out.append(w)
    for make, forms, topics in (
            (todo, ("entry_unknown_field", "update_unknown_field", "row_at_top_level", "bad_status"), 3),
            (bash, ("near_name", "doubled_root", "moved", "other_checkout"), 3),
            (notes, ("near_copy", "exists"), 6)):
        for i, (form, topic, wording, pad) in enumerate(spread(list(itertools.product(forms, range(topics))), WORDINGS, PADS)):
            w = make(form, topic, i)
            w.update(id=f"{w['kind'].split('_')[0]}-{form}-{topic}", wording=wording, pad=pad)
            out.append(w)
    return out


def turns_of(w):
    """The user turns of a world with its padding in place, and the files the padding reads."""
    if w["pad"] == "none":
        return {}, [w["setup"], w["event"]]
    files, pad = filler()
    return files, [*pad, w["setup"], w["event"]] if w["pad"] == "before" else [w["setup"], *pad, w["event"]]
