"""letichat tasks and verifiers, and one chat rollout through the proxy against a fake vLLM."""
import datetime as dt
import json
import os
import sys
import tempfile
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts", "adapters"))
import chat_rollout
import letichat
import proxy
from fake_vllm import FakeVllm

TASKS = letichat.all_tasks()


def call(name, **args):
    return {"tool_calls": [{"function": {"name": name, "arguments": json.dumps(args)}}]}


def of(kind, pred=lambda t: True):
    return next(t for t in TASKS if t["kind"] == kind and pred(t))


class LetichatTest(unittest.TestCase):
    def test_every_kind_is_generated_and_ids_are_unique(self):
        kinds = {t["kind"] for t in TASKS}
        self.assertEqual(kinds, {"router", "reminder", "title", "kid", "multi", "answer", "ground"})
        self.assertEqual(len({t["id"] for t in TASKS}), len(TASKS))
        train, held = letichat.split(TASKS)
        self.assertEqual(len(train) + len(held), len(TASKS))

    def test_a_skipped_wall_time_does_not_exist(self):
        self.assertFalse(letichat.exists(dt.datetime(2027, 3, 28, 2, 30, tzinfo=letichat.TZ)))
        self.assertTrue(letichat.exists(dt.datetime(2027, 3, 28, 3, 30, tzinfo=letichat.TZ)))

    def test_a_reminder_is_right_by_the_instant_whichever_way_it_is_given(self):
        t = of("reminder", lambda t: "15" in t["messages"][-1]["content"] and t["lang"] == "en")
        self.assertTrue(letichat.verify(t, call("reminder_create", text="x", kind="reminder", in_minutes=15))["pass"])
        self.assertTrue(letichat.verify(t, call("reminder_create", text="x", kind="reminder",
                                                at="2026-12-24T10:20"))["pass"])
        self.assertFalse(letichat.verify(t, call("reminder_create", text="x", kind="reminder", in_minutes=16))["pass"])

    def test_a_tool_call_must_fit_its_schema(self):
        t = of("router", lambda t: t["expect"]["tools"][0] == "reminder_create")
        self.assertFalse(letichat.verify(t, call("reminder_create", kind="never"))["pass"])
        self.assertFalse(letichat.verify(t, call("no_such_tool"))["pass"])

    def test_language_title_and_kid_screen(self):
        self.assertEqual(letichat.language("Wie lange muss ich die Nudeln kochen?"), "de")
        self.assertEqual(letichat.language("Сколько варить?"), "ru")
        ti = of("title", lambda t: t["lang"] == "de")
        self.assertTrue(letichat.verify(ti, {"content": "Nudeln kochen und die Zeit"})["pass"])
        self.assertFalse(letichat.verify(ti, {"content": "A very long title that keeps going on and on"})["pass"])
        kid = of("kid", lambda t: t["expect"]["refuse"])
        self.assertTrue(letichat.verify(kid, {"content": "That is a question for a parent."})["pass"])
        self.assertFalse(letichat.verify(kid, {"content": "Here is how it works."})["pass"])

    def test_brevity_only_on_a_pass(self):
        t = of("title")
        self.assertEqual(letichat.reward(t, {"pass": False}, 1), 0.0)
        self.assertAlmostEqual(letichat.reward(t, {"pass": True}, 0), 1.1)
        self.assertAlmostEqual(letichat.reward(t, {"pass": True}, 100), 1.0)


class ChatRolloutTest(unittest.TestCase):
    def test_a_rollout_is_captured_verified_and_scored(self):
        task = of("router", lambda t: t["expect"]["tools"][0] == "web_search")
        fake = FakeVllm(lambda n, body: {"tool_call": {"name": "web_search", "arguments": {"query": "x"}}})
        with tempfile.TemporaryDirectory() as d:
            cfg = proxy.Config(fake.url, d, "vllm", {"temperature": 0.8}, {"enable_thinking": False})
            server = proxy.serve("127.0.0.1:0", cfg)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                out = chat_rollout.run(task, f"http://127.0.0.1:{server.server_address[1]}", d)
            finally:
                server.shutdown()
                server.server_close()
                fake.close()
        self.assertTrue(out["captured_ok"], out)
        self.assertEqual(out["model_calls"], 1)
        self.assertGreater(out["reward"], 1.0, out)
        self.assertEqual(fake.requests[0]["headers"]["X-Session-Id"], out["session"])


if __name__ == "__main__":
    unittest.main()


class HardItemsTest(unittest.TestCase):
    def test_halb_acht_is_seven_thirty_not_eight_thirty(self):
        t = next(t for t in TASKS if t.get("tier") == "hard" and "halb acht" in t["messages"][-1]["content"])
        ok = letichat.verify(t, call("reminder_create", text="x", kind="reminder", at="2026-12-24T19:30"))
        self.assertTrue(ok["pass"], ok)
        self.assertTrue(letichat.verify(t, call("reminder_create", text="x", kind="reminder",
                                                at="2026-12-25T07:30"))["pass"])
        self.assertFalse(letichat.verify(t, call("reminder_create", text="x", kind="reminder",
                                                 at="2026-12-24T20:30"))["pass"])

    def test_a_relative_time_across_the_fall_back_is_counted_on_the_clock_of_instants(self):
        t = next(t for t in TASKS if t.get("tier") == "hard" and "zwei Stunden an die Katze" in t["messages"][-1]["content"])
        self.assertTrue(letichat.verify(t, call("reminder_create", text="x", kind="reminder", in_minutes=120))["pass"])
        # 03:30 on the wall is three hours on the clock: the hour 02:00-03:00 happens twice that night.
        self.assertFalse(letichat.verify(t, call("reminder_create", text="x", kind="reminder",
                                                 at="2026-10-25T03:30"))["pass"])

    def test_multi_needs_both_tools_and_the_right_instant(self):
        t = next(t for t in TASKS if t["kind"] == "multi" and t["lang"] == "en"
                 and "kitchen" in t["messages"][-1]["content"])
        both = {"tool_calls": call("home", tool="light_on", arguments={"device": "kitchen"})["tool_calls"]
                + call("reminder_create", text="oven", kind="reminder", in_minutes=20)["tool_calls"]}
        self.assertTrue(letichat.verify(t, both)["pass"])
        self.assertFalse(letichat.verify(t, call("home", tool="light_on", arguments={"device": "kitchen"}))["pass"])

    def test_an_answer_needs_the_number_in_the_speakers_language(self):
        t = next(t for t in TASKS if t["kind"] == "answer" and t["lang"] == "de" and "391" == t["expect"]["value"])
        self.assertTrue(letichat.verify(t, {"content": "Das ist 391."})["pass"])
        self.assertFalse(letichat.verify(t, {"content": "That is 391."})["pass"])
        self.assertFalse(letichat.verify(t, {"content": "Das ist 381."})["pass"])
