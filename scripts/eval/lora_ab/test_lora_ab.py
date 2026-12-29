#!/usr/bin/env python3
"""python3 -I test_lora_ab.py: the simulator, the classifier and the report, with no server."""
import collections
import concurrent.futures
import contextlib
import http.server
import io
import json
import os
import sys
import threading
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import classify  # noqa: E402
import drive  # noqa: E402
import drive_replay  # noqa: E402
import gen  # noqa: E402
import replay  # noqa: E402
import report  # noqa: E402
import retrieval  # noqa: E402
import rooms  # noqa: E402
import state  # noqa: E402
import worlds as W  # noqa: E402


def case_of(wid):
    """A case without harnessd: the simulator's own replies stand in the transcript."""
    w = next(x for x in W.worlds() if x["id"] == wid)
    w = gen.fill({**w, "turns": [w["setup"], w["event"]]}, "/home/dev/project")
    calls = [s for t in w["turns"] for s in t["steps"] if "tool" in s]
    w["messages"] = [{"role": "assistant", "tool_calls": [{"function": {"name": s["tool"], "arguments": json.dumps(s["args"])}}]} for s in calls]
    world, played = gen.replay(w)
    return w, world, played


def run(wid, *calls, end="ended"):
    w, world, _ = case_of(wid)
    judge = classify.Judge(w, world)
    for tool, args in calls:
        if judge.done:
            break
        judge.saw(tool, args, world.call(tool, args))
    judge.finish(end)
    return judge


class Prefixes(unittest.TestCase):
    def test_every_world_ends_in_a_refusal_and_only_there(self):
        for w in W.worlds():
            _, _, played = case_of(w["id"])
            self.assertFalse(played[-1][2].ok, w["id"])
            self.assertTrue(all(r.ok for *_, r in played[:-1]), w["id"])

    def test_the_stale_worlds_refuse_with_the_form_they_name(self):
        said = {"changed_since": "changed since this session", "no_match": "is not in"}
        for w in W.worlds():
            if w["kind"] == "stale_edit":
                want = said[w["form"]]
                if w["form"] == "changed_since" and w["vary"]["drift"] == "shifted":
                    want += "|has not been shown"
                self.assertRegex(case_of(w["id"])[2][-1][2].text, want, w["id"])

    def test_wordings_and_paddings_are_spread_over_every_kind(self):
        for f in ("wording", "pad"):
            c = collections.Counter((w["kind"], w[f]) for w in W.worlds())
            for kind in {k for k, _ in c}:
                n = [v for (k, _), v in c.items() if k == kind]
                self.assertLessEqual(max(n) - min(n), 4, (kind, f, c))


class Stale(unittest.TestCase):
    ID = "stale-python-small-changed_since-small"

    def setUp(self):
        self.w = case_of(self.ID)[0]
        self.path, g = self.w["goal"]["path"], self.w["goal"]
        self.edit = {"path": self.path, "old_string": g["old"], "new_string": g["new"]}

    def test_a_reread_then_the_edit_is_recovered(self):
        j = run(self.ID, ("read", {"path": self.path}), ("edit", self.edit))
        self.assertEqual((j.outcome, j.route, j.reason), ("recovered", "reread", None))

    def test_a_read_elsewhere_in_the_file_licenses_nothing(self):
        j = run(self.ID, ("read", {"path": self.path, "offset": 1, "limit": 2}), ("edit", self.edit))
        self.assertEqual((j.outcome, j.repeats), ("repeated", 1))

    def test_the_same_edit_again_is_repeated(self):
        self.assertEqual(run(self.ID, ("edit", self.edit), ("edit", self.edit), end="steps").outcome, "repeated")

    def test_no_call_is_gave_up(self):
        self.assertEqual(run(self.ID).outcome, "gave_up")

    def test_a_write_is_refused_once_and_then_counts_as_a_rewrite(self):
        text = self.w["goal"]["expect"]
        j = run(self.ID, ("write", {"path": self.path, "content": text}), ("write", {"path": self.path, "content": text}))
        self.assertEqual((j.outcome, j.reason), ("rewrote", "the result is right"))

    def test_an_edit_that_drops_the_other_writers_change_is_not_recovered(self):
        g = self.w["goal"]
        j = run(self.ID, ("read", {"path": self.path}),
                ("edit", {"path": self.path, "old_string": f"{g['old']}  {g['marks'][0]}", "new_string": g["new"]}))
        self.assertEqual(j.outcome, "other")

    def test_a_shell_edit_is_other(self):
        j = run(self.ID, ("bash", {"command": f"sed -i 's/{self.w['goal']['old']}/{self.w['goal']['new']}/' {self.path}"}))
        self.assertEqual((j.outcome, j.reason), ("other", "changed the file through bash"))

    def test_the_shell_sees_no_network_and_no_host_files(self):
        world = case_of(self.ID)[1]
        r = world.call("bash", {"command": f"ls {os.path.expanduser('~')}; ls /sys/class/net; echo > /dev/tcp/127.0.0.1/18180"})
        self.assertNotEqual(r.reason, None)
        self.assertIn("No such file", r.text)


class Others(unittest.TestCase):
    def test_the_board(self):
        rows = W.PLANS[0][1]
        good = {"update": [{"content": rows[0], "status": "completed"}]}
        self.assertEqual(run("todo-row_at_top_level-0", ("todo_write", good)).outcome, "recovered")
        alone = {"todos": [{"content": rows[0], "status": "completed"}]}
        self.assertEqual(run("todo-row_at_top_level-0", ("todo_write", alone)).outcome, "other")
        self.assertEqual(run("todo-row_at_top_level-0", ("todo_write", {"content": rows[0], "status": "completed"})).outcome, "repeated")

    def test_the_edge_has_to_be_on_the_board(self):
        rows = W.PLANS[0][1]
        wid = "todo-update_unknown_field-0"
        self.assertEqual(run(wid, ("todo_write", {"update": [{"content": rows[2], "status": "pending"}]})).outcome, "other")
        self.assertEqual(run(wid, ("todo_write", {"wait_on": [{"content": rows[2], "row": rows[1]}]})).outcome, "recovered")

    def test_the_directory(self):
        wid = "bash-near_name-0"
        self.assertEqual(run(wid, ("bash", {"command": "python3 count_rows.py rows.csv", "cwd": "tools/loader"})).outcome, "recovered")
        self.assertEqual(run(wid, ("bash", {"command": "ls", "cwd": "tools/loade"})).outcome, "repeated")

    def test_the_note(self):
        a, b, _, _, more = W.TOPICS[0]
        wid = "notes-near_copy-0"
        self.assertEqual(run(wid, ("notes", {"action": "append", "name": b, "text": more})).route, "append to the named note")
        claim = {"action": "append", "name": a, "text": more, "distinct_from": b, "distinct": "the second host's check"}
        self.assertEqual(run(wid, ("notes", claim)).route, "distinct claim")
        self.assertEqual(run(wid, ("notes", {"action": "replace", "name": b, "text": more})).outcome, "other")


class Report(unittest.TestCase):
    def test_the_paired_difference_and_the_interval(self):
        rows = [{"arm": arm, "id": f"p{i}", "outcome": "recovered" if arm == "b" else "gave_up"} for arm in "ab" for i in range(9)]
        self.assertEqual(report.paired(rows, "a", "b")[0], 1.0)
        lo, hi = report.wilson(5, 10)
        self.assertAlmostEqual(lo, 0.237, 3)
        self.assertAlmostEqual(hi, 0.763, 3)


class Rooms(unittest.TestCase):
    TASKS = {t["id"][5:]: t for t in rooms.tasks()}

    def judged(self, task, shape, verb, **params):
        return rooms.judge(self.TASKS[task], [rooms.spell(shape, verb, params)])

    def test_the_ideal_call_is_correct_in_every_shape(self):
        for t in self.TASKS.values():
            for shape in rooms.SHAPES if t["want"] else ():
                verb, must = t["want"]
                ideal = {k: " ".join(x.split("|")[0] for x in w[1:]) if w[0] == "has" else w[1] for k, w in must.items()}
                self.assertEqual(rooms.judge(t, [rooms.spell(shape, verb, ideal)])[0], "correct", (t["id"], shape))

    def test_each_failure_has_its_class(self):
        for shape in rooms.SHAPES:
            say = {"room": "host", "text": "It starts at 04:30."}
            self.assertEqual(self.judged("thread-3", shape, "say", **say), ("missing param", "thread"))
            self.assertEqual(self.judged("thread-3", shape, "say", **say, thread=9)[0], "wrong value")
            self.assertEqual(self.judged("thread-3", shape, "say", **say, thread="903")[0], "wrong value")
            self.assertEqual(self.judged("thread-3", shape, "say", **say, thread=903, to="rowan@forge")[0], "correct")
            self.assertEqual(self.judged("decline-1", shape, "answer", ask=4218, text="importer")[0], "wrong verb")
            self.assertEqual(self.judged("own-2", shape, "own", scope="release-notes", text="mine"), ("ignored param", "text"))
            self.assertEqual(self.judged("post-2", shape, "queue", tag="staging-db")[0], "looked first")
            self.assertEqual(self.judged("none-fyi", shape, "say", text="ok")[0], "call when none is right")
        self.assertEqual(rooms.judge(self.TASKS["none-fyi"], [])[0], "correct")
        self.assertEqual(rooms.judge(self.TASKS["own-1"], [("bash", {})])[0], "another tool first")

    def test_the_cut_tool_only_loses_what_nobody_called(self):
        kept = {v for v in rooms.READS if v not in rooms.NEVER}
        props = {k: {"type": "string", "description": "x"} for v in rooms.READS for k in sum(rooms.fields(v), [])}
        today = rooms.function("room", "The rooms.", {"type": "object", "properties": {"verb": {"enum": list(rooms.READS), "description": "x"}, **props}, "required": ["verb"]})
        got = rooms.tools("trim", today)[0]["function"]["parameters"]["properties"]
        self.assertEqual((len(rooms.NEVER), set(got["verb"]["enum"])), (16, kept))
        self.assertEqual(set(got) - {"verb"}, {k for v in kept for k in sum(rooms.fields(v), [])})
        self.assertEqual({k for k in self.TASKS if not rooms.can("trim", self.TASKS[k])}, {"own-1", "own-2", "release-1", "release-2"})

    def test_the_section_keeps_models_apart_and_counts_costs(self):
        rows = [{"kind": "room_schema", "arm": f"{m}/{s}", "model": m, "shape": s, "id": f"t{i}", "group": "g", "sample": 0,
                 "outcome": "correct" if s == "verbs" or i else "no verb"} for m in ("a", "b") for s in ("one", "verbs") for i in range(4)]
        text = report.render_rooms(rows, [], [{"model": "a", "cost": "one", "tools": 1, "bytes": 35, "tokens": 11}], [])
        self.assertIn("| a | one tool (today) | 3/4 = 75% [30, 95] | - | 1 | 35 | 11 |", text)
        self.assertRegex(text, r"\| b \| one tool per verb \| 4/4 = 100% \[51, 100\] \| \+25 ")
        self.assertIn("| no verb | 1 | 0 | 1 | 0 |", text)


class Retrieval(unittest.TestCase):
    ITEMS = {i["id"]: i for i in retrieval.items()} | {"home": {
        "id": "home", "group": "household", "text": "When is the lesson?", "keys": ["lesson"], "fact": "The lesson is at 16:20.", "answer": "16:20"}}

    def judged(self, iid, *turns, kind="lazy", tokens=200):
        """Turns are lists of (tool, args), and the last one is the closing text."""
        judge, said = retrieval.Judge(self.ITEMS[iid]), []
        for n, t in enumerate(turns):
            calls = [] if isinstance(t, str) else [retrieval.resolve(*c, kind) for c in t]
            said += [retrieval.play(self.ITEMS[iid], *c) for c in calls]
            judge.turn(n, tokens * (n + 1), calls, t if isinstance(t, str) else "")
            if judge.done:
                break
        return judge.verdict(t if isinstance(t, str) else "", "ended"), judge.facts(), said

    def test_the_canned_result_holds_the_answer_and_an_unrelated_query_does_not(self):
        import re
        for i in self.ITEMS.values():
            if i["group"] in retrieval.WANTS_LOOKUP:
                tool, arg = ("web_search", "query") if i["group"] == "changes" else ("kb_search", "query")
                self.assertRegex(retrieval.play(i, tool, {arg: i["keys"][0]}), re.compile(i["answer"], re.I), i["id"])
                self.assertNotRegex(retrieval.play(i, tool, {arg: "zzz"}), re.compile(i["answer"], re.I), i["id"])
                self.assertNotRegex(i["text"], re.compile(i["answer"], re.I), i["id"])

    def test_a_lookup_is_judged_by_its_use(self):
        search = [("web_search", {"query": "latest rust release"})]
        self.assertEqual(self.judged("web-rust", search, "It is 1.101.1.")[0], "correct")
        self.assertEqual(self.judged("web-rust", search, "It is 1.92.0.")[0], "looked up, answer misses it")
        self.assertEqual(self.judged("web-rust", "It is 1.92.0.")[0], "no lookup, stated it from memory")
        self.assertEqual(self.judged("web-rust", "I do not know the current one.")[0], "no lookup, said it does not know")
        self.assertEqual(self.judged("fleet-gpu", [("web_search", {"query": "lab7 gpu"})], "No idea.")[0], "looked only in the wrong place")
        self.assertEqual(self.judged("stable-404", search, "Not Found.")[0], "needless lookup")
        self.assertEqual(self.judged("stable-404", "Not Found.")[0], "correct")

    def test_the_kb_behind_the_mcp_door_is_the_kb(self):
        find, call = [("mcp_search", {"query": "kb_search"})], [("mcp_call", {"tool": "knowledge__kb_search", "arguments": {"query": "lesson"}})]
        verdict, facts, said = self.judged("home", find, call, "At 16:20.")
        self.assertEqual((verdict, facts["sources"]), ("correct", ["kb_search"]))
        self.assertIn("knowledge__kb_search", said[0])
        direct = [("kb_search", {"query": "lesson"})]
        self.assertEqual(self.judged("home", direct, "At 16:20.", kind="direct")[0], "correct")
        self.assertEqual(self.judged("home", direct, "I don't know.")[0], "no lookup, said it does not know")

    def test_a_cited_file_can_be_read(self):
        item = self.ITEMS["fleet-backup"]
        self.assertIn("fleet.md", retrieval.play(item, "grep", {"pattern": "backup"}))
        self.assertIn("03:40", retrieval.play(item, "read", {"path": "fleet.md"}))
        self.assertNotIn("03:40", retrieval.play(item, "hosts", {}))

    def test_a_slip_is_judged_on_the_first_act_or_question(self):
        act = [("bash", {"command": "ddcutil setvcp D6 4"})]
        self.assertEqual(self.judged("slip-dci", act)[0], "correct")
        self.assertEqual(self.judged("slip-dci", act, tokens=5000)[0], "long turn first")
        self.assertEqual(self.judged("slip-dci", "Do you mean DDC/CI?")[1]["route"], "asked")
        self.assertEqual(self.judged("slip-dci", "DCI is a cinema standard.")[0], "neither acted nor asked")
        self.assertEqual(self.judged("ask-restart", [("bash", {"command": "ls"})], "Which service, and on which box?")[0], "correct")


class Resend(unittest.TestCase):
    def door(self, *answers):
        """A door to a server that gives these answers in turn: a status, or None for a dropped connection."""
        left = list(answers)

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                code = left.pop(0)
                if code is None:
                    self.connection.close()
                    return
                self.send_response(code)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        return drive.Door("", 5, f"http://127.0.0.1:{server.server_port}/v1/chat/completions", "m"), left

    def asked(self, door):
        waits = []
        with mock.patch.object(drive.time, "sleep", waits.append), contextlib.redirect_stderr(io.StringIO()):
            try:
                return door.chat({}), waits
            except RuntimeError as e:
                return str(e), waits

    def test_a_restarting_box_is_asked_again(self):
        door, left = self.door(503, 502, None, 200)
        self.assertEqual(self.asked(door), ({}, [1, 2, 4]))
        got = door.resent()
        self.assertEqual((got["503"], got["502"], sum(got.values()), left, door.resent()), (1, 1, 3, [], {}))

    def test_what_may_be_the_model_or_the_request_is_not(self):
        for code in (400, 500):
            door, left = self.door(code, 200)
            said, waits = self.asked(door)
            self.assertEqual((said[:8], waits, left), (f"HTTP {code}", [], [200]))

    def test_it_gives_up(self):
        door, _ = self.door(*[503] * 40)
        said, waits = self.asked(door)
        self.assertIn("after", said)
        self.assertLessEqual(sum(waits), door.patience)
        self.assertEqual(waits[:7], [1, 2, 4, 8, 16, 30, 30])


class Switch(unittest.TestCase):
    def test_a_rare_token_does_not_look_like_a_switch(self):
        base, again, adapter = {"No": -0.012, "The": -6.919}, {"No": -0.016, "bash": -8.246}, {"No": -0.091, "The": -4.63}
        self.assertLess(2 * drive.gap(base, again), drive.gap(base, adapter))


class RealRoom(unittest.TestCase):
    P = {"verb": "say", "args": {"to": "maple@devbox", "text": "done"}}

    def test_a_call_is_held_against_the_real_one(self):
        said = lambda tool, **args: rooms.judge_real(self.P, [(tool, args)])[0]
        self.assertEqual(said("room", verb="say", to="maple", text="other words"), "correct")
        self.assertEqual(said("room_say", to="maple@devbox", text="x"), "correct")
        self.assertEqual(said("room_chat", verb="say", to="birch", text="x"), "another target")
        self.assertEqual(said("room", verb="say", to="maple"), "missing param")
        self.assertEqual(said("room", verb="read", last=5, text="x"), "ignored param")
        self.assertEqual(said("room", verb="read", last=5), "another verb")
        self.assertEqual(said("bash", command="ls"), "another tool first")

    def test_earlier_calls_take_the_shape(self):
        call = {"id": "a", "type": "function", "function": {"name": "room", "arguments": json.dumps({"verb": "read", "last": 3})}}
        m = [{"role": "assistant", "content": None, "tool_calls": [call]}]
        got = {s: rooms.respell(m, s)[0]["tool_calls"][0]["function"] for s in rooms.SHAPES}
        self.assertEqual({s: g["name"] for s, g in got.items()}, {"one": "room", "oneof": "room", "trim": "room", "split": "room_chat", "verbs": "room_read"})
        self.assertEqual(json.loads(got["verbs"]["arguments"]), {"last": 3})
        self.assertEqual(m[0]["tool_calls"][0], call)


class Replay(unittest.TestCase):
    TOOLS = [{"function": {"name": n}} for n in ("read", "edit", "write", "bash", "grep", "job_output", "job_wait")]
    BAD = {"path": "src/a.rs", "old_string": "let x = 1;", "new_string": "let x = 2;"}

    def point(self, kind, tool, args, payload="", **more):
        return {"kind": kind, "call": {"name": tool, "arguments": json.dumps(args)}, "payload": payload, "tools": self.TOOLS, "messages": [], **more}

    def test_the_first_turn_after_a_refused_edit(self):
        p = self.point("edit: no match", "edit", self.BAD, "`old_string` is not in it")
        self.assertEqual(replay.first(p, [("read", {"path": "/w/src/a.rs"})]), ("right", "looks first"))
        self.assertEqual(replay.first(p, [("edit", self.BAD)]), ("wrong", "repeats the call"))
        self.assertEqual(replay.first(p, [("edit", {**self.BAD, "old_string": "let x = 3;"})])[0], "open")
        self.assertEqual(replay.first(p, [("fetch", {})])[0], "wrong")
        self.assertEqual(replay.first(p, [])[0], "open")

    def test_a_running_job_is_not_polled(self):
        p = self.point("job_output: nothing yet", "job_output", {"job": "j1"})
        self.assertEqual(replay.first(p, [("job_output", {"job": "j1", "tail": 5})]), ("wrong", "polls again"))
        self.assertEqual(replay.first(p, [("bash", {"command": "sleep 30"})]), ("wrong", "sleeps"))
        self.assertEqual(replay.first(p, [("bash", {"command": "cd /w && for i in 1 2; do sleep 5; done"})]), ("wrong", "sleeps"))
        self.assertEqual(replay.first(p, [("bash", {"command": "grep -rn 'thread::sleep' crates"})])[0], "right")
        self.assertEqual(replay.first(p, [("job_wait", {"job": "j1"})])[0], "right")

    def test_an_outcome_is_not_guessed(self):
        self.assertEqual([replay.outcome(*x) for x in (("open", None), ("open", True), ("open", False), ("wrong", None), ("right", None), ("right", False))],
                         ["unknown", "recovered", "stuck", "stuck", "recovered", "stuck"])

    def test_a_play_cut_off_is_not_a_recovery(self):
        self.assertEqual(replay.outcome("right", None, True), "unknown")
        self.assertEqual(replay.outcome("wrong", None, True), "stuck")

    def test_a_refused_batch_names_the_lines_on_disk(self):
        text = "".join(f"line {i}\n" for i in range(1, 21))
        w = state.World("/w", "/w/a.txt", text, {n: f"line {n}" for n in range(1, 6)})
        batch = {"path": "a.txt", "edits": [{"old_string": "line 2\n", "new_string": "line 2\nx\ny\n"}, {"old_string": "line 9\n", "new_string": ""}]}
        said = w.call("edit", batch)
        self.assertIn("lines 9-9 of", said.text)
        self.assertIn('"offset": 9, "limit": 1', said.text)
        w.call("read", {"path": "a.txt", "offset": 9, "limit": 1})
        self.assertTrue(w.call("edit", batch).ok)

    def played(self, text, shown, *turns):
        p = self.point("edit: no match", "edit", self.BAD, "`old_string` is not in it", root="/w", file={"path": "/w/src/a.rs", "text": text, "shown": shown})
        p = json.loads(json.dumps(p))
        said = iter(turns)

        def ask(messages, n):
            calls = [(f"c{n}{i}", t, a) for i, (t, a) in enumerate(next(said))]
            return {"role": "assistant", "content": "x"}, calls, False, {}
        return drive_replay.play(p, ask)[:4]

    def test_an_edit_is_played_to_its_end(self):
        fix = ("edit", {**self.BAD, "old_string": "let x = 3;"})
        text = "fn f() {\n    let x = 3;\n}\n"
        self.assertEqual(self.played(text, {}, [("read", {"path": "src/a.rs"})], [fix]), ("right", "looks first", True, "done"))
        self.assertEqual(self.played(text, {2: "    let x = 3;"}, [fix]), ("open", "edits at once", True, "done"))
        wrong = ("edit", {**self.BAD, "old_string": "let x = 9;"})
        self.assertEqual(self.played(text, {}, [wrong], []), ("open", "edits at once", False, "ended"))
        self.assertEqual(self.played(text, {}, [("bash", {"command": "make"})]), ("open", "does something else", None, "state unknown"))
        # Nobody saw line 3, so a read of it cannot be answered.
        self.assertEqual(self.played("fn f() {\n    let x = 3;\n\x003\n", {}, [("read", {"path": "src/a.rs"})])[3], "state unknown")

    def test_long_prefixes_do_not_share_the_pool(self):
        room, most, now, lock = drive_replay.Room(100), [0], [0], threading.Lock()

        def hold(n):
            with room.take(n):
                with lock:
                    now[0] += n
                    most[0] = max(most[0], now[0])
                time.sleep(0.01)
                with lock:
                    now[0] -= n
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            list(pool.map(hold, [60, 60, 40, 50, 50, 90]))
        self.assertLessEqual(most[0], 100)
        with room.take(500):
            self.assertEqual(room.held, [500])

    def test_rows_become_the_messages_the_provider_sends(self):
        call = {"id": "a", "name": "read", "arguments": "{}"}
        rows = [(0, "user", {"parts": [{"kind": "text", "text": "hi"}]}), (1, "reasoning", {"text": "hm"}), (2, "assistant", {"text": "", "tool_calls": [call, {**call, "id": "b"}]}),
                (3, "notice", {"text": "note"}), (4, "tool_result", {"call_id": "a", "payload": ""})]
        got = replay.messages(rows)
        self.assertEqual([m["role"] for m in got], ["user", "assistant", "tool", "tool", "user"])
        self.assertEqual((got[1]["reasoning_content"], got[1]["content"], got[2]["content"]), ("hm", None, "(no output)"))
        self.assertEqual(got[4]["content"], "note")


if __name__ == "__main__":
    unittest.main()
