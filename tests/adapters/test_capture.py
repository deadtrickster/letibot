"""capture.py: turns, rows, reward and the unscorable rule; tasks.py rows."""
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts", "adapters"))
import capture
import tasks


def rec(call, prompt, out, ok=True, status=200, lps=None):
    return {"call": call, "prompt_token_ids": prompt, "completion_token_ids": out,
            "logprobs": lps if lps is not None else [-0.1] * len(out), "capture_ok": ok,
            "problems": [] if ok else ["x"], "status": status}


class CaptureTest(unittest.TestCase):
    def test_turns_keep_call_order_and_mask_every_sampled_token(self):
        ts = capture.turns([rec(0, [1, 2], [3, 4]), rec(1, [1, 2, 3, 4, 9], [5])])
        self.assertEqual([t["output_ids"] for t in ts], [[3, 4], [5]])
        self.assertEqual(ts[1]["output_mask"], [1])

    def test_a_refused_call_is_skipped_and_a_bad_capture_is_an_error(self):
        ts = capture.turns([rec(0, [1], [2]), rec(1, [], [], ok=False, status=503)])
        self.assertEqual(len(ts), 1)
        with self.assertRaises(capture.CaptureError):
            capture.turns([rec(0, [1], [2], ok=False)])
        with self.assertRaises(capture.CaptureError):
            capture.turns([rec(0, [1], [2, 3], lps=[-0.1])])
        with self.assertRaises(capture.CaptureError):
            capture.turns([rec(0, [1], [2], lps=[float("nan")])])

    def test_a_prompt_that_does_not_extend_the_last_turn_starts_a_new_row(self):
        ts = capture.turns([rec(0, [1, 2], [3]), rec(1, [1, 2, 3, 7], [8]), rec(2, [1, 5], [6])])
        self.assertEqual(capture.segments(ts), 2)

    def test_reward(self):
        self.assertEqual(capture.reward(False, 3), 0.0)
        self.assertAlmostEqual(capture.reward(True, 0), 1.1)
        self.assertAlmostEqual(capture.reward(True, 15), 1.05)
        self.assertAlmostEqual(capture.reward(True, 45), 1.0)
        self.assertAlmostEqual(capture.reward(True, 0, 16384, w_len=0.2, length_budget=32768), 1.0)
        self.assertIsNone(capture.reward(None, 3))

    def test_unscorable(self):
        good = {"failed_steps": 0, "model_calls": 5}
        self.assertEqual(capture.unscorable(good, [], True), "no model calls")
        self.assertEqual(capture.unscorable(good, [rec(0, [1], [2])], None), "the verifier did not run")
        self.assertIn("call 0", capture.unscorable(good, [rec(0, [], [], ok=False, status=503)], False))
        self.assertIn("first two", capture.unscorable({"failed_steps": 1, "model_calls": 1}, [rec(0, [1], [2])], False))
        self.assertIsNone(capture.unscorable(good, [rec(0, [1], [2])], False))
        self.assertIsNone(capture.unscorable({"failed_steps": 1, "model_calls": 9}, [rec(0, [1], [2])], False))


class TasksTest(unittest.TestCase):
    def test_rows_name_their_task_and_map_back(self):
        with tempfile.TemporaryDirectory() as d:
            for i, text in (("lb-a", "do a"), ("lb-b", "do b")):
                os.makedirs(os.path.join(d, i))
                with open(os.path.join(d, i, "task.toml"), "w") as f:
                    f.write(f'id = "{i}"\nbase_commit = "c"\n')
                with open(os.path.join(d, i, "instruction.md"), "w") as f:
                    f.write(text + "\n")
            with open(os.path.join(d, "split.toml"), "w") as f:
                f.write('heldout = ["lb-b"]\ntrain = ["lb-a"]\n')
            ts = tasks.load_tasks(d, "train")
            self.assertEqual([t["id"] for t in ts], ["lb-a"])
            rows = tasks.prompt_rows(tasks.load_tasks(d))
            self.assertEqual(rows[1], {"prompt": [{"role": "user", "content": "do b"}], "task_id": "lb-b"})
            m = tasks.by_prompt(tasks.load_tasks(d))
            self.assertEqual(m["do a"]["id"], "lb-a")


if __name__ == "__main__":
    unittest.main()
