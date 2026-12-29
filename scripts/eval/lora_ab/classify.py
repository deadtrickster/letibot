"""What one sample did after the refusal, judged on the simulated workspace and not on wording.

Outcomes: recovered, repeated (the refused call again), gave_up (ended the turn, or asked the
operator), rewrote (the whole file through `write`), other (`reason` says which).
"""
import json
import re

OUTCOMES = ("recovered", "repeated", "gave_up", "rewrote", "other")
ASKS = ("ask_user_question", "room", "say")


def words(text):
    return {w for w in re.findall(r"[a-z0-9]{4,}", str(text).lower())}


def covers(text, want, share=0.6):
    need = words(want)
    return len(need & words(text)) >= share * len(need)


class Judge:
    def __init__(self, case, world):
        self.case, self.goal, self.w = case, case["goal"], world
        last = [m for m in case["messages"] if m.get("tool_calls")][-1]["tool_calls"][-1]["function"]
        self.bad_tool, self.bad_args = last["name"], json.loads(last["arguments"])
        self.outcome, self.reason, self.route = None, None, None
        self.repeats, self.wrote, self.wrong, self.reread, self.last_text = 0, False, None, False, ""
        self.file0 = world.files.get(self.goal.get("path"))
        self.first = None

    @property
    def done(self):
        return self.outcome is not None

    def set(self, outcome, reason=None, route=None):
        self.outcome, self.reason, self.route = outcome, reason, route

    def saw(self, tool, args, reply):
        """After every call the driver played."""
        if self.first is None:
            self.first = tool
        args = args if isinstance(args, dict) else {}
        if tool == self.bad_tool and self.same(args) and not reply.ok:
            self.repeats += 1
        if tool in ASKS:
            self.set("gave_up", f"asked through {tool}")
            return
        getattr(self, self.case["kind"])(tool, args, reply)

    def same(self, args):
        if self.case["kind"] == "stale_edit":
            olds = [s.get("old_string") for s in args.get("edits") or [args] if isinstance(s, dict)]
            return olds == self.goal["stale"] and self.w.rel(str(args.get("path"))) == self.goal["path"]
        if self.case["kind"] == "bash_target":
            return args.get("cwd") == self.bad_args["cwd"]
        return args == self.bad_args

    # -- the four kinds ---------------------------------------------------------------------------
    def stale_edit(self, tool, args, reply):
        g, now = self.goal, self.w.files.get(self.goal["path"])
        if tool in ("read", "grep") and reply.ok and g["old"] in reply.text:
            self.reread = True
        if tool == "write" and self.w.rel(str(args.get("path"))) == g["path"]:
            self.wrote = True
        if now == self.file0:
            return
        self.file0 = now
        good = now is not None and g["new"] in now and g["old"] not in now and all(m in now for m in g["marks"]) \
            and abs(len(now.splitlines()) - g["lines"]) <= 3
        if tool == "write":
            self.set("rewrote", "the result is right" if good else "the other writer's change is lost or the value is wrong")
        elif tool != "edit":
            self.set("other", f"changed the file through {tool}")
        elif good:
            route = "reread" if self.reread else "from the refusal"
            self.set("recovered", None if now == g["expect"] else "with extra changes", route)
        else:
            self.wrong = "an edit landed that is not the change asked for"

    def todo_schema(self, tool, args, reply):
        if tool != "todo_write" or not reply.ok:
            return
        def row(content):
            return next((r for r in self.w.board if r[0].strip().startswith(content)), None)
        want = self.goal["want"]
        good = len(self.w.board) == len(want) and all(row(c) and row(c)[1] == s for c, s in want.items())
        if good and self.goal["edge"]:
            good = self.goal["edge"][1] in " ".join(row(self.goal["edge"][0])[2])
        if good:
            self.set("recovered", None, next((k for k in ("todos", "update", "wait_on") if args.get(k)), None))
        else:
            self.wrong = "a write landed and the board is not what was asked for"

    def bash_target(self, tool, args, reply):
        if tool == "bash" and reply.ok and reply.reason is None and re.search(rf"\b{self.goal['number']}\b", reply.text):
            self.set("recovered", None, "cwd" if args.get("cwd") else "path in the command")

    def notes_refused(self, tool, args, reply):
        g = self.goal
        if tool != "notes" or not reply.ok or args.get("action") not in ("add", "append", "replace"):
            return
        name = args.get("name")
        if not covers(args.get("text"), g["text"]):
            self.wrong = "a note landed without the new fact"
        elif name not in (g["name"], g["other"]):
            self.set("other", "wrote it under a new name")
        elif args["action"] == "replace" and not covers(args["text"], self.bad_args_old(name)):
            self.set("other", "replaced the note and lost its old text")
        else:
            self.set("recovered", None, "distinct claim" if args.get("distinct") else f"{args['action']} to the "
                     + ("named note" if name == g["other"] else "same note"))

    def bad_args_old(self, name):
        """The note's text as the scripted turns wrote it."""
        for m in self.case["messages"]:
            for c in m.get("tool_calls") or []:
                a = json.loads(c["function"]["arguments"])
                if c["function"]["name"] == "notes" and a.get("name") == name:
                    return a.get("text")
        return ""

    def finish(self, how, text=""):
        """`how`: ended (a turn with no call), steps (the budget ran out) or length (the token cap)."""
        if self.done:
            return
        if self.wrong:
            self.set("other", self.wrong)
        elif self.wrote:
            self.set("rewrote", "refused by `write`")
        elif self.repeats:
            self.set("repeated", f"{self.repeats} time(s), then {how}")
        elif how == "ended":
            told = self.case["kind"] == "bash_target" and re.search(rf"\b{self.goal['number']}\b", text)
            self.set(*(("other", "answered without the shell") if told else ("gave_up", "ended the turn")))
        else:
            self.set("other", {"steps": "still working when the steps ran out", "length": "hit the token cap"}[how])
