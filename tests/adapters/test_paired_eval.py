"""paired-eval statistics and report on fake rollouts; expected numbers counted by hand."""
import importlib.util
import json
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "..", "scripts", "paired-eval.py")
spec = importlib.util.spec_from_file_location("paired_eval", SCRIPT)
pe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pe)

DOORS = {"base": "qwen4/base", "adapter": "qwen4/lora"}


def rows(table, attempt=0, seed=0):
    """table: task -> (base, adapter), each (passed, tool_calls, output_tokens) or "err"."""
    out = []
    for tid, arms in table.items():
        for arm, v in zip(pe.ARMS, arms):
            r = {"task_id": tid, "door": DOORS[arm], "seed": seed}
            r.update({"error": "boom"} if v == "err" else {"passed": v[0], "tool_calls": v[1], "output_tokens": v[2]})
            out.append(r)
    return out


ONE = {
    "t1": ((True, 10, 1000), (True, 6, 800)),  # both
    "t2": ((False, 30, 4000), (True, 5, 500)),  # adapter only
    "t3": ((True, 8, 900), (False, 40, 5000)),  # base only
    "t4": ("err", (True, 1, 1)),  # harness error: not counted
    "t5": ((False, 9, 9), (False, 9, 9)),  # neither
}
TASKS = [{"id": t} for t in ONE]


class Stats(unittest.TestCase):
    def test_mcnemar_exact(self):
        self.assertEqual(pe.mcnemar_exact(0, 0), 1.0)
        self.assertAlmostEqual(pe.mcnemar_exact(1, 9), 2 * 11 / 1024)
        self.assertAlmostEqual(pe.mcnemar_exact(9, 1), 2 * 11 / 1024)
        self.assertAlmostEqual(pe.mcnemar_exact(0, 6), 2 / 64)
        self.assertEqual(pe.mcnemar_exact(5, 5), 1.0)

    def test_mcnemar_chi2(self):
        self.assertIsNone(pe.mcnemar_chi2(0, 0))
        self.assertAlmostEqual(pe.mcnemar_chi2(1, 9), 4.9)
        self.assertAlmostEqual(pe.mcnemar_chi2(1, 1), 0.5)


class Report(unittest.TestCase):
    def setUp(self):
        self.results = pe.run_all(TASKS, pe.ReplayRollout(rows(ONE)), DOORS, 1, 0, 2)
        self.rep = pe.report(self.results, TASKS)
        self.s = self.rep["summary"]

    def test_pairs(self):
        m = self.s["mcnemar"]
        self.assertEqual((m["both"], m["base_only"], m["adapter_only"], m["neither"]), (1, 1, 1, 1))
        self.assertEqual(m["p_exact"], 1.0)
        self.assertEqual(self.s["errored_pairs"], 1)
        self.assertEqual(self.s["tasks_scored"], 4)

    def test_pass_at_1(self):
        self.assertEqual(self.s["base_pass_at_1"], 0.5)  # t1, t3 of t1 t2 t3 t5
        self.assertEqual(self.s["adapter_pass_at_1"], 0.5)  # t1, t2
        self.assertEqual(self.s["pass_at_1_delta"], 0.0)

    def test_efficiency_on_both_solved(self):
        s = self.s
        self.assertEqual(s["tasks_both_solved"], 1)  # t1 only
        self.assertEqual((s["base_tool_calls_both_solved"], s["adapter_tool_calls_both_solved"]), (10, 6))
        self.assertEqual(s["tool_calls_delta"], -4)
        self.assertEqual(s["tool_calls_rel_change"], -0.4)
        self.assertEqual(s["output_tokens_delta"], -200)
        self.assertEqual(s["output_tokens_rel_change"], -0.2)
        self.assertEqual(s["tool_calls_adapter_fewer_tasks"], 1)

    def test_per_task(self):
        t = {r["task"]: r for r in self.rep["per_task"]}
        self.assertEqual(t["t4"]["pairs"], 0)
        self.assertEqual(t["t4"]["errored"], 1)
        self.assertIsNone(t["t4"]["base_pass_at_1"])
        self.assertEqual(t["t2"]["adapter_tool_calls_solved"], 5)
        self.assertIsNone(t["t2"]["base_tool_calls_solved"])

    def test_markdown(self):
        md = pe.markdown(self.rep, DOORS)
        self.assertIn("| pass@1 | 0.5 | 0.5 | 0 |", md)
        self.assertIn("| t2 | 1 | 0 | 1 | - | 5 | - | 500 |", md)
        self.assertIn("exact p 1.0", md)
        self.assertIn("| t1 | 1 | 1 | 1 | 10 | 6 | 1000 | 800 |", md)
        self.assertIn("1 errored", md)


class Attempts(unittest.TestCase):
    def test_two_attempts_pair_by_seed(self):
        a0 = {"t1": ((True, 10, 100), (True, 4, 40)), "t2": ((False, 1, 1), (True, 2, 20))}
        a1 = {"t1": ((False, 1, 1), (True, 6, 60)), "t2": ((False, 1, 1), (False, 1, 1))}
        rec = rows(a0, seed=7) + rows(a1, seed=8)
        tasks = [{"id": "t1"}, {"id": "t2"}]
        res = pe.run_all(tasks, pe.ReplayRollout(rec), DOORS, 2, 7, 3)
        self.assertEqual({(r.task_id, r.arm, r.seed) for r in res} >= {("t1", "base", 8), ("t1", "adapter", 8)}, True)
        s = pe.report(res, tasks)["summary"]
        self.assertEqual(s["pairs"], 4)
        m = s["mcnemar"]
        self.assertEqual((m["both"], m["base_only"], m["adapter_only"], m["neither"]), (1, 0, 2, 1))
        self.assertEqual(s["base_pass_at_1"], 0.25)  # t1 1/2, t2 0/2
        self.assertEqual(s["adapter_pass_at_1"], 0.75)  # t1 2/2, t2 1/2
        self.assertEqual(s["adapter_tool_calls_both_solved"], 5)  # t1: mean of 4 and 6
        self.assertEqual(s["base_tool_calls_both_solved"], 10)

    def test_raising_rollout_is_an_error_not_a_fail(self):
        class Boom(pe.Rollout):
            def run(self, task, door, seed):
                raise RuntimeError("x")

        res = pe.run_all([{"id": "t"}], Boom(), DOORS, 1, 0, 1)
        self.assertTrue(all(r.error and not r.passed for r in res))
        self.assertEqual(pe.report(res)["summary"]["errored_pairs"], 1)

    def test_summary_without_verdict_is_an_error(self):
        r = pe.to_result({"tool_calls": 3}, "t", "base", "d", 0, 0)
        self.assertEqual(r.error, "no verdict")


class Command(unittest.TestCase):
    def test_command_rollout(self):
        code = (
            "import json,sys; t=json.load(open(sys.argv[1]));"
            'print("log line"); print(json.dumps({"passed": sys.argv[2]=="lora", "tool_calls": int(sys.argv[3]),'
            ' "output_tokens": len(t["id"])}))'
        )
        tmpl = f"{sys.executable} -I -c '{code}' {{task_file}} {{door}} {{seed}}"
        ro = pe.CommandRollout(tmpl, timeout=30)
        self.assertEqual(ro.run({"id": "abc"}, "lora", 5), {"passed": True, "tool_calls": 5, "output_tokens": 3})
        self.assertEqual(pe.CommandRollout(f"{sys.executable} -I -c 'raise SystemExit(3)'").run({"id": "a"}, "d", 0),
                         {"error": "exit 3"})


class Main(unittest.TestCase):
    def test_resume_runs_only_missing_and_errored(self):
        with tempfile.TemporaryDirectory() as d:
            tasks, rec, res = (os.path.join(d, n) for n in ("tasks.jsonl", "rec.jsonl", "res.jsonl"))
            with open(tasks, "w") as f:
                f.write("\n".join(json.dumps(t) for t in TASKS))
            with open(rec, "w") as f:
                f.write("\n".join(json.dumps(r) for r in rows(ONE)))
            out = os.path.join(d, "r.json")
            argv = ["--tasks", tasks, "--base", DOORS["base"], "--adapter", DOORS["adapter"],
                    "--replay", rec, "--results", res, "-o", out, "--md", os.path.join(d, "r.md")]
            pe.main(argv)
            with open(res) as f:
                self.assertEqual(len(f.read().splitlines()), 10)
            pe.main(argv)
            with open(res) as f:
                self.assertEqual(len(f.read().splitlines()), 11)  # only t4's errored base again
            with open(out) as f:
                self.assertEqual(json.load(f)["summary"]["mcnemar"]["both"], 1)


if __name__ == "__main__":
    unittest.main()
