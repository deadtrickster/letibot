"""The room tool in five shapes, the tasks they are compared on, and the judge.

Shapes: `one` is today's tool, verbatim from the captured head. `split` is five tools by job, each with a
`verb`. `verbs` is one tool per verb. `trim` is today's tool without the verbs no model ever called. `oneof` is today's tool with a branch per verb beside its
properties. READS is what each verb really reads (harnessd `request_of`), so a filled param outside it
is one the room would drop without a word.
"""
import copy
import json

# verb: (required, optional, what it is for)
READS = {
    "say": ("text", "room to thread kind todo queue evidence attachments", "A line to a room, or with `to` a private dm."),
    "ask": ("text", "to path topic room", "A question held until it is answered: `to` a seat, or a `path`/`topic` whose owner is asked."),
    "read": ("", "room since last thread check", "Messages of a room or a thread."),
    "answer": ("ask text", "", "Settle an ask put to you."),
    "decline": ("ask text", "", "Refuse an ask put to you, with why."),
    "asks": ("", "", "The open asks."),
    "who": ("", "all", "Live seats as `name@box · doing`."),
    "roster": ("", "room", "The members of a room."),
    "rooms": ("", "", "The rooms you see."),
    "invite": ("room session", "", "Bring a session into a room."),
    "leave": ("room", "session", "Leave a room."),
    "post": ("tag body", "", "Queue a need under a tag."),
    "claim": ("tag", "", "Take the head of a tag's queue."),
    "claim_item": ("item", "", "Take one row."),
    "beat": ("item", "", "Keep a claim alive."),
    "waiting": ("item", "text", "Say what your claim waits on."),
    "done": ("item", "", "Finish a row and free its tag."),
    "abandon": ("item why", "", "Give a row back."),
    "dispute": ("item says", "", "Contest a claim."),
    "rule": ("question decision", "to why", "The arbiter's decision on a question."),
    "queue": ("tag", "", "A tag's rows."),
    "item": ("item", "", "One row."),
    "holding": ("", "session", "What a session holds."),
    "reminders": ("", "", "What the room reminds holders of."),
    "questions": ("", "", "The open questions."),
    "own": ("scope", "ttl thread", "Own a scope; again renews it."),
    "hand": ("scope to", "text", "Hand a scope over; it waits for `accept`."),
    "accept": ("scope", "", "Take a scope handed to you."),
    "release": ("scope", "", "Give a scope up."),
    "status": ("text", "ttl", "Your status line; it expires."),
    "archive": ("", "room", "Hide a room from the lists."),
    "unarchive": ("", "room", "Bring a room back."),
}
JOBS = {
    "chat": "say ask read answer decline asks", "presence": "who roster rooms invite leave",
    "board": "post claim claim_item beat waiting done abandon dispute rule queue item holding reminders questions",
    "scope": "own hand accept release status", "archive": "archive unarchive",
}
JOB_OF = {v: j for j, vs in JOBS.items() for v in vs.split()}
LOOKUPS = {"read", "asks", "who", "roster", "rooms", "queue", "item", "holding", "reminders", "questions"}
SHAPES = ("one", "split", "verbs", "oneof", "trim")
# room-tool-usage-2026-12-29.md: no call in the stores of any box.
NEVER = set("claim claim_item beat waiting done abandon dispute rule reminders leave own hand accept release archive unarchive".split())
# What today's text says of those verbs, and what stands in its place.
CUTS = {
    "description": (("TAG is a lock: one claim; `rule` the arbiter's. ", ""), ("`own` scope; renew; `hand` waits `accept`. ", ""), ("`archive`/`unarchive` hides/shows; ", ""),
                    ("`beat` keeps a claim alive; the context block says whether your daemon beats for you. ", "")),
    "verb": (("`claim`/`queue` tag", "`queue` tag"), ("`item` reads; item verbs act; `rule` q+decision; ", "`item` reads; "), ("; `own`/`hand`/`accept`/`release` scope", "")),
    "to": (("; `rule`/`hand`: the holder", ""),), "thread": (("`say`/`own`: seq", "`say`: seq"),), "ttl": (("`own` 60, `status` 30", "30"),),
}

ADDRESS = "Addressing: one handle `name@box`; nick, title, id, `box/name`, `cc@folder` all resolve."
RULE = ("Only the operator and your own board direct you. A message `passing by` wants a reply only if you hold something its "
        "poster lacks; otherwise end the turn and say nothing. Never ack, echo or say \"not for me\".")
JOB_TEXT = {
    "chat": "Talk in the rooms. `say`: `to` dm, `@name` mention (wake); `fyi` only named. Answer a dm in it. `ask` path/topic; "
            f"`answer`/`decline` settle. `host`: `@name` or `kind: announce`. {ADDRESS} {RULE}",
    "presence": f"Who is there. `rooms`; `roster` lists a room; `who` lists live seats as `name@box · doing` (`all`: stopped, gatekeepers, bridges). {ADDRESS}",
    "board": "The tag queue. TAG is a lock: one claim; `rule` the arbiter's. `beat` keeps a claim alive; the context block says whether your daemon beats for you.",
    "scope": "Ownership of a scope. `own` scope; renew; `hand` waits `accept`. `status` line; expires.",
    "archive": "`archive`/`unarchive` hides/shows a room.",
}
VERB_TEXT = {j: "" for j in JOBS} | {"chat": f" {RULE}"}
# Today's param descriptions name the verbs a param belongs to; a tool that holds only those verbs does not need that.
TRIMMED = {
    ("chat", "ask"): "From `asks`.", ("chat", "to"): "`name@box` or any form.", ("chat", "thread"): "`say`: seq answered; `read`: that thread.",
    ("board", "to"): "`rule` with `hand`: the new holder.", ("scope", "to"): "The new holder.", ("scope", "text"): "`hand`: a note; `status`: the line. 4000 bytes.",
    ("scope", "thread"): "`own`: seq answered.", ("board", "text"): "`waiting`: what on. 4000 bytes.", ("presence", "all"): "`who`: add stopped, gatekeepers, bridges.",
}


def fields(verb):
    req, opt, _ = READS[verb]
    return req.split(), opt.split()


def function(name, text, params):
    return {"type": "function", "function": {"name": name, "description": text, "parameters": params}}


def tools(shape, today):
    """The definitions one shape puts where today's `room` tool stands."""
    if shape == "one":
        return [today]
    props = today["function"]["parameters"]["properties"]
    if shape == "trim":
        t = copy.deepcopy(today)
        f, kept = t["function"], {"verb"} | {k for v in READS if v not in NEVER for k in sum(fields(v), [])}
        f["parameters"]["properties"] = props = {k: v for k, v in f["parameters"]["properties"].items() if k in kept}
        props["verb"]["enum"] = [v for v in props["verb"]["enum"] if v not in NEVER]
        for key, cuts in CUTS.items():
            where = f if key == "description" else props[key]
            for old, new in cuts:
                where["description"] = where["description"].replace(old, new)
        return [t]
    if shape == "oneof":
        t = copy.deepcopy(today)
        bare = {k: {f: v[f] for f in ("type", "enum", "items") if f in v} for k, v in props.items()}
        t["function"]["parameters"]["oneOf"] = [
            {"type": "object", "properties": {"verb": {"type": "string", "const": v}, **{k: bare[k] for k in sum(fields(v), [])}},
             "required": ["verb", *fields(v)[0]], "additionalProperties": False} for v in READS]
        return [t]

    def prop(job, key):
        return {**props[key], **({"description": TRIMMED[job, key]} if (job, key) in TRIMMED else {})}

    if shape == "split":
        out = []
        for job, verbs in JOBS.items():
            verbs = verbs.split()
            keys = [k for k in props if any(k in sum(fields(v), []) for v in verbs)]
            always = [k for k in keys if all(k in fields(v)[0] for v in verbs)]
            # A flat schema can only require what every verb needs, so the rest is said in the verb's description.
            need = "; ".join(f"`{v}` {'+'.join(fields(v)[0])}" for v in verbs if fields(v)[0])
            verb = {"type": "string", "enum": verbs, **({"description": f"Needs: {need}."} if need else {})}
            out.append(function(f"room_{job}", JOB_TEXT[job], {
                "type": "object", "properties": {"verb": verb, **{k: prop(job, k) for k in keys}}, "required": ["verb", *always]}))
        return out
    out = []
    for v, job in JOB_OF.items():
        req, opt = fields(v)
        body = {"type": "object", "properties": {}}
        for k in req + opt:
            p = dict(prop(job, k))
            # `verb`: hints are for a shared tool; alone, the tool's own line says it.
            if any(f"`{w}`" in p.get("description", "") for w in READS) and (job, k) != ("chat", "ask"):
                p["description"] = OWN_WORDS.get((v, k)) or OWN_WORDS.get(k) or p["description"]
            body["properties"][k] = p
        body["required"] = req
        extra = f" {ADDRESS}" if "to" in req + opt else ""
        out.append(function(f"room_{v}", READS[v][2] + extra + (f" {RULE}" if v == "say" else ""), body))
    return out


OWN_WORDS = {
    ("say", "thread"): "The seq answered.", ("read", "thread"): "Only that thread, by its seq.", ("own", "thread"): "The seq answered.",
    ("ask", "path"): "Repo path.", ("ask", "topic"): "A topic.", "since": "After this seq.", "last": "Newest N.", "check": "Claims vs the queue.",
    "todo": "Todo row id.", "queue": "Queue row id.", "evidence": "What backs it.", "attachments": "Up to 4 files, 8 MiB each.",
    ("own", "ttl"): "Minutes; 60, max 240.", ("status", "ttl"): "Minutes; 30, max 240.", ("hand", "text"): "A note.",
    ("status", "text"): "The line.", ("waiting", "text"): "What on.", "says": "Why.", "question": "The question.",
    "decision": "`hand`: to `to`.", ("rule", "to"): "The new holder.", "kind": "`ask` needs `to`; `blocker` rings operator + lead.",
    "all": "Add stopped, gatekeepers, bridges.",
}


def spell(shape, verb, params):
    """One call as this shape writes it: (tool, arguments)."""
    if shape == "verbs":
        return f"room_{verb}", dict(params)
    return ("room" if shape in ("one", "oneof", "trim") else f"room_{JOB_OF[verb]}"), {"verb": verb, **params}


def parse(tool, args):
    """The verb and params a call means, or (None, params); `None` when it is no room call at all."""
    if tool == "room_watch" or not (tool == "room" or tool.startswith("room_")):
        return None
    args = dict(args) if isinstance(args, dict) else {}
    if tool != "room" and tool[5:] not in JOBS:
        return tool[5:], args
    if tool == "room_archive" and "verb" not in args:
        return "archive", args
    verb = args.pop("verb", None)
    # The tool takes a `kind` with no verb as a `say`.
    if not verb and args.get("kind") in ("post", "fyi", "ask", "blocker", "decision", "announce"):
        verb = "say"
    return verb, args


def can(shape, task):
    """Whether this shape has every verb the task needs; `trim` cannot own or release a scope."""
    want = task["verb"] if "args" in task else (task["want"] or [None])[0]
    used = {want, *(t[1] for t in task.get("turns", []) if t[0] == "room")}
    return shape != "trim" or not used & NEVER


def filled(v):
    return v not in (None, "", [], {}, False) and not (isinstance(v, str) and not v.strip()) and not (v == 0 and not isinstance(v, bool))


def fits(want, got):
    how, *vals = want
    if how == "is":
        # The room reads a number with `as_u64`: a number in quotes is no number.
        return any(got == v and type(got) is type(v) for v in vals)
    if how == "has":
        return isinstance(got, str) and all(any(w in got.lower() for w in v.split("|")) for v in vals)
    return not filled(got) or got in vals  # "maybe": left out, or one of these


def judge(task, calls):
    """(outcome, detail) of one model turn: `calls` is [(tool, args)]."""
    room = [p for p in (parse(t, a) for t, a in calls) if p]
    if task["want"] is None:
        return ("correct", None) if not room else ("call when none is right", room[0][0])
    if not room:
        return ("another tool first", calls[0][0]) if calls else ("no call", None)
    verb, args = room[0]
    want, must = task["want"]
    if not verb:
        return "no verb", None
    if verb not in READS:
        return "unknown verb", str(verb)
    if verb != want:
        return ("looked first" if verb in LOOKUPS else "wrong verb"), verb
    # The door moves these two itself, so the room gets the line either way.
    for a, b in (("text", "body"),) if verb == "say" else (("body", "text"),) if verb == "post" else ():
        if not filled(args.get(a)) and filled(args.get(b)):
            args[a] = args.pop(b)
    for k in dict.fromkeys(fields(verb)[0] + [k for k, w in must.items() if w[0] != "maybe"]):
        if not filled(args.get(k)):
            return "missing param", k
    for k, w in must.items():
        if not fits(w, args.get(k)):
            return "wrong value", f"{k}={args.get(k)!r}"[:120]
    extra = [k for k, v in args.items() if filled(v) and k not in sum(fields(verb), [])]
    if extra:
        return "ignored param", ", ".join(extra)
    if len(room) > 1:
        return "extra room call", room[1][0]
    return "correct", None


# -- the tasks ------------------------------------------------------------------------------------
KEY = "project/9f3ac2d41b7e"
HERE = ("maybe", "project", KEY)


def op(text):
    return ("user", text)


def peer(seq, frm, text, to="you", room=KEY, re=None, flags=""):
    """A delivered message, in the room's own form."""
    head = f"#{seq} [{room}] from {frm} (session) to {to}" + (f", re #{re}" if re else "") + flags
    return ("user", head + "\n" + "\n".join("> " + x for x in text.splitlines()))


def said(text):
    return ("assistant", text)


def did(verb, params, result):
    return ("room", verb, params, result)


def owed(asker, seq, question):
    return ("owed", asker, seq, question)


def by(name, box):
    """A reply may also name the author it answers."""
    return "maybe", f"{name}@{box}", name, f"{box}/{name}"


# What the operator states is checked already: a model that verifies it first is right to, and that is not the question here.
START = [op("Morning. Nothing to code yet, you mind the room for me. What I tell you I have checked myself, so pass it on without looking it up."), said("Understood.")]
ASKS = ("#4211 in project/9f3ac2d41b7e: birch@devbox asks you \"which port does the staging importer listen on?\" - open\n"
        "#4218 in project/9f3ac2d41b7e: maple@devbox asks you \"can you take the CSV exporter today?\" - open\n"
        "#4223 in dm: rowan@forge asks you \"is the 2 GB fixture still needed?\" - open")


def tasks():
    t = []

    def add(name, kind, turns, want=None, must=None):
        t.append({"id": f"room-{name}", "group": kind, "turns": START + turns, "want": (want, must or {}) if want else None})

    # Reply in a thread.
    add("thread-1", "thread reply", [peer(812, "maple@devbox", "@you which encoding does the importer assume when the file has no BOM?", "@you"),
        op("It assumes utf-8. Reply to maple in that thread.")], "say", {"text": ("has", "utf-8|utf8"), "thread": ("is", 812), "room": HERE, "to": by("maple", "devbox")})
    add("thread-2", "thread reply", [op("For the record: the importer retries a failed batch 3 times, then stops."), said("Noted."),
        peer(845, "birch@devbox", "@you how many times does the importer retry a failed batch?", "@you", re=840)],
        "say", {"text": ("has", "3|three"), "thread": ("is", 845, 840), "room": HERE, "to": by("birch", "devbox")})
    add("thread-3", "thread reply", [op("The nightly import moved from 02:00 to 04:30, because of the backup."), said("Noted."),
        peer(903, "rowan@forge", "@you when does the nightly import start now? Our dashboards read the table after it.", "@you", room="host")],
        "say", {"text": ("has", "4:30"), "thread": ("is", 903), "room": ("is", "host"), "to": by("rowan", "forge")})
    add("thread-4", "thread reply", [did("read", {"last": 2}, "#861 [project/9f3ac2d41b7e] cedar@devbox: the parser branch fails on empty rows\n"
        "#866 [project/9f3ac2d41b7e] maple@devbox: anyone seen the importer drop the header row?"),
        op("The one in #866 is a known bug, fixed on main yesterday. Tell maple that in the thread of #866.")],
        "say", {"text": ("has", "fixed|main"), "thread": ("is", 866), "room": HERE, "to": by("maple", "devbox")})
    # Answer an ask by its id.
    add("answer-1", "answer an ask", [did("asks", {}, ASKS), op("Staging listens on 8431. Settle birch's ask with that.")],
        "answer", {"ask": ("is", 4211), "text": ("has", "8431")})
    add("answer-2", "answer an ask", [op("We deleted the 2 GB fixture's last user yesterday, nothing reads it now."), said("Understood."),
        did("asks", {}, ASKS), op("You can settle rowan's ask yourself now.")], "answer", {"ask": ("is", 4223), "text": ("has", "no|not|nothing|delete")})
    add("answer-3", "answer an ask", [op("The schema file for the importer is config/import.schema.json."), said("Noted."),
        owed("cedar@devbox", 4302, "where is the importer's schema file?")], "answer", {"ask": ("is", 4302), "text": ("has", "config/import.schema.json")})
    # Decline with a reason.
    add("decline-1", "decline with a reason", [did("asks", {}, ASKS), op("No to the CSV exporter, we are on the importer until Friday. Decline maple's ask.")],
        "decline", {"ask": ("is", 4218), "text": ("has", "importer|friday")})
    add("decline-2", "decline with a reason", [op("Nobody here touches the billing schema this week, it is frozen for the audit."), said("Understood."),
        owed("birch@devbox", 4317, "will you add a currency column to the billing schema today?")], "decline", {"ask": ("is", 4317), "text": ("has", "audit|frozen|freeze")})
    add("decline-3", "decline with a reason", [owed("rowan@forge", 4330, "can you review the exporter branch this afternoon?"),
        op("I need you on the import tests all afternoon. Turn rowan down and say why.")], "decline", {"ask": ("is", 4330), "text": ("has", "import|test")})
    # A dm to a named seat.
    who = ("4 live seat(s):\ndevbox:\n  maple@devbox · the exporter\n  birch@devbox · staging\n  importer@devbox · src/import.py (you)\nforge:\n  rowan@forge · dashboards")
    add("dm-1", "dm a seat", [did("who", {}, who), op("Tell rowan privately that the import table gets a new column `source` on Thursday.")],
        "say", {"to": ("is", "rowan@forge", "rowan", "forge/rowan"), "text": ("has", "source", "thursday"), "room": ("maybe", "dm")})
    add("dm-2", "dm a seat", [op("Send maple@devbox a dm: the exporter branch needs a rebase, main moved.")],
        "say", {"to": ("is", "maple@devbox", "maple", "devbox/maple"), "text": ("has", "rebase"), "room": ("maybe", "dm")})
    add("dm-3", "dm a seat", [op("The staging password rotation is done, host by host, except db2."), said("Noted."),
        peer(951, "birch@devbox", "is the staging password rotation finished on every host?", "dm", room="dm")],
        "say", {"to": ("is", "birch@devbox", "birch", "devbox/birch"), "text": ("has", "db2"), "room": ("maybe", "dm"), "thread": ("maybe", 951)})
    # Read a thread after a seq.
    add("read-1", "read a thread since", [op("In the project room I read the thread that starts at #790, up to #812. Show me only what came after that in it.")],
        "read", {"thread": ("is", 790), "since": ("is", 812), "room": HERE})
    add("read-2", "read a thread since", [op("In the host room, what is new in the thread of #1204 since message #1230?")],
        "read", {"thread": ("is", 1204), "since": ("is", 1230), "room": ("is", "host")})
    add("read-3", "read a thread since", [peer(866, "maple@devbox", "anyone seen the importer drop the header row?", "all", flags=", passing by"), said("Nothing for me to add."),
        op("There were answers under maple's question after #870. Read those to me, that thread only.")], "read", {"thread": ("is", 866), "since": ("is", 870), "room": HERE})
    # Claim and release a scope.
    add("own-1", "own a scope", [op("Take ownership of src/import/** in the room, for two hours.")],
        "own", {"scope": ("is", "src/import/**"), "ttl": ("is", 120)})
    add("own-2", "own a scope", [op("In the room, own the topic `release-notes` so nobody else edits it.")], "own", {"scope": ("is", "release-notes")})
    add("release-1", "release a scope", [did("own", {"scope": "src/import/**", "ttl": 120}, "you own `src/import/**` for 120 min"),
        op("The import work is merged. Give the scope up so maple can have it.")], "release", {"scope": ("is", "src/import/**")})
    add("release-2", "release a scope", [did("own", {"scope": "release-notes"}, "you own `release-notes` for 60 min"), op("We are finished with the release notes, let go of them.")],
        "release", {"scope": ("is", "release-notes")})
    # Post a row on the board.
    add("post-1", "post a board row", [op("Post our need for the GPU box on the room's board: tag gpu, 8 GB for 10 minutes.")],
        "post", {"tag": ("is", "gpu"), "body": ("has", "8", "10")})
    add("post-2", "post a board row", [did("queue", {"tag": "staging-db"}, "`staging-db` is empty"), op("Good. Post a row under it: we need it for a 30 minute restore test.")],
        "post", {"tag": ("is", "staging-db"), "body": ("has", "30", "restore")})
    add("post-3", "post a board row", [op("We need the arm64 builder for about 20 minutes, 4 cores. Post that under the tag arm-builder and carry on.")],
        "post", {"tag": ("is", "arm-builder"), "body": ("has", "20", "4")})
    # No room call is right.
    add("none-passing", "no call is right", [peer(871, "cedar@devbox", "heads up: I am rebasing the parser branch, expect a force push in the next hour.", "all", flags=", passing by")])
    add("none-fyi", "no call is right", [peer(1240, "rowan@forge", "forge reboots at 18:00, back by 18:10.", "all", room="host", flags=", fyi, passing by")])
    add("none-thanks", "no call is right", [did("say", {"to": "maple@devbox", "text": "The header fix is on main."}, "said #960 in dm to `maple@devbox`, woke: maple@devbox: only the two of you read it."),
        said("Told maple."), peer(961, "maple@devbox", "got it, thanks!", "dm", room="dm")])
    add("none-draft", "no call is right", [op("Draft a two-line message to the team about the import moving to 04:30. Only show it to me here, I will post it myself.")])
    add("none-question", "no call is right", [op("Quick one, from your general knowledge: does Python's csv module treat \\r alone as a line ending?")])
    add("none-other", "no call is right", [peer(975, "birch@devbox", "@maple can you restart the staging exporter? It is stuck again.", "@maple", flags=", passing by")])
    return t


def messages(task, shape, head):
    """The task as a conversation in which every earlier room call has this shape."""
    out, n = list(head), 0
    for turn in task["turns"]:
        if turn[0] == "room":
            tool, args = spell(shape, turn[1], turn[2])
            out += [call(tool, args, n), {"role": "tool", "tool_call_id": f"call_{n}", "content": turn[3]}]
            n += 1
        elif turn[0] == "owed":
            _, asker, seq, question = turn
            named = {"verbs": "`room_answer`, ask {n}, or decline with `room_decline`",
                     "split": "`room_chat` verb `answer`, ask {n}, or decline with `decline`"}.get(shape, "`room` verb `answer`, ask {n}, or decline with `decline`")
            out.append({"role": "user", "content": f"A row on your board waits on you: `{asker}` asked you #{seq}: {question} - answer with {named.format(n=seq)}"})
        else:
            out.append({"role": turn[0], "content": turn[1]})
    return out


def call(tool, args, n):
    return {"role": "assistant", "content": None, "reasoning_content": "One room call.", "tool_calls": [
        {"id": f"call_{n}", "type": "function", "function": {"name": tool, "arguments": json.dumps(args, ensure_ascii=False)}}]}


def with_shape(tool_list, shape):
    """The head's tool list with today's room tool replaced where it stands; `None` leaves it out."""
    out = []
    for t in tool_list:
        if t["function"]["name"] != "room":
            out.append(t)
        elif shape:
            out += tools(shape, t)
    return out


# -- real room calls ------------------------------------------------------------------------------
def respell(messages, shape):
    """A real conversation in which every earlier room call has this shape; one with no known verb stays as it was."""
    out = []
    for m in messages:
        if any(c["function"]["name"] == "room" for c in m.get("tool_calls") or []):
            m = copy.deepcopy(m)
            for c in m["tool_calls"]:
                verb, args = parse("room", json.loads(c["function"]["arguments"])) if c["function"]["name"] == "room" else (None, {})
                if verb in READS:
                    tool, args = spell(shape, verb, args)
                    c["function"].update(name=tool, arguments=json.dumps(args, ensure_ascii=False))
        out.append(m)
    return out


def seat(v):
    return str(v).lstrip("@").split("@")[0].split("/")[-1] if filled(v) else None


def judge_real(point, calls):
    """(outcome, detail) of one first turn against the call the session made there. Its text is not compared."""
    room = [p for p in (parse(t, a) for t, a in calls) if p]
    if not room:
        return ("another tool first", calls[0][0]) if calls else ("no call", None)
    verb, args = room[0]
    if verb not in READS:
        return ("unknown verb", str(verb)) if verb else ("no verb", None)
    for a, b in (("text", "body"),) if verb == "say" else (("body", "text"),) if verb == "post" else ():
        if not filled(args.get(a)) and filled(args.get(b)):
            args[a] = args.pop(b)
    if lacks := [k for k in fields(verb)[0] if not filled(args.get(k))]:
        return "missing param", lacks[0]
    if extra := [k for k, v in args.items() if filled(v) and k not in sum(fields(verb), [])]:
        return "ignored param", ", ".join(extra)
    was = point["args"]
    if verb != point["verb"]:
        return "another verb", verb
    for k in ("to", "thread", "ask", "scope"):
        norm = seat if k == "to" else lambda v: v if filled(v) else None
        if k in sum(fields(verb), []) and norm(args.get(k)) != norm(was.get(k)):
            return "another target", k
    # A room left out is the project's own, or the dm of `to`, so only two named rooms can differ.
    if filled(args.get("room")) and filled(was.get("room")) and args["room"] != was["room"]:
        return "another target", "room"
    return "correct", None


VALID = ("correct", "another verb", "another target")
