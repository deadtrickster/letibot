"""harness-metrics on a hand-built store; every expected number is counted by hand below.

    python3 -I -m unittest discover -s tests/adapters
"""
import importlib.util
import json
import os
import sqlite3
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "..", "scripts", "harness-metrics.py")
spec = importlib.util.spec_from_file_location("harness_metrics", SCRIPT)
hm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hm)

DAY = hm.DAY_MS
UNTIL = 1_800_000_000_000
T0 = UNTIL - DAY
MARK = "SECRET-TEXT-MARKER"


def event(db, ts, kind, sid=None, xid=None, tid=None, name=None, outcome=None, n3=None, attrs=None):
    db.execute(
        "INSERT INTO event (ts_ms, daemon, build, session_id, transcript_id, turn_id, kind, name, outcome, n3, attrs)"
        " VALUES (?, 'd', 'b', ?, ?, ?, ?, ?, ?, ?, ?)",
        (ts, sid, xid, tid, kind, name, outcome, n3, json.dumps(attrs) if attrs is not None else None),
    )


def turn(db, sid, xid, tid, start, end, door, outcome, rounds, calls, errors, out, model, events):
    event(db, start, "turn.start", sid, xid, tid, attrs={"model": model})
    for i, (tool, outc, edit) in enumerate(events):
        event(db, start + 10 + i, "tool.call", sid, None, tid, tool, outc, attrs={"edit": edit, "repairs": 0})
    attrs = {"door": door, "rounds": rounds, "tool_calls": calls, "tool_errors": errors}
    event(db, end, "turn.end", sid, xid, tid, model, outcome, out, attrs)


class Items:
    def __init__(self, db, xid):
        self.db, self.xid, self.seq = db, xid, 0

    def add(self, at, kind, obj):
        self.db.execute(
            "INSERT INTO transcript_item (transcript_id, seq, item_id, kind, item_json, created_at)"
            " VALUES (?, ?, ?, ?, ?, ?)",
            (self.xid, self.seq, f"{self.xid}-{self.seq}", kind, json.dumps(obj), at),
        )
        self.seq += 1

    def call(self, at, calls):
        tc = [{"id": cid, "name": n, "arguments": json.dumps(a) if isinstance(a, dict) else a} for cid, n, a in calls]
        self.add(at, "assistant", {"type": "assistant", "text": MARK, "tool_calls": tc, "truncated": False})

    def result(self, at, cid, name, outcome, edits=False):
        r = {"type": "tool_result", "call_id": cid, "name": name, "outcome": {"outcome": outcome}, "payload": MARK}
        if edits:
            r["edits"] = [{"path": MARK}]
        self.add(at, "tool_result", r)


def build(root):
    os.makedirs(os.path.join(root, "projects"))
    s = sqlite3.connect(os.path.join(root, "shared.db"))
    s.execute("CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, model_id TEXT NOT NULL, role TEXT)")
    s.execute("INSERT INTO session VALUES ('s1', ?, 'qwen4/qwen4-35b-a3b', 'coder')", (MARK,))
    s.execute("INSERT INTO session VALUES ('s2', ?, 'darwin/darwin-180b', 'leticode')", (MARK,))
    s.execute("INSERT INTO session VALUES ('s3', ?, 'glm-coding/glm-5.4', 'coder')", (MARK,))
    s.commit()

    m = sqlite3.connect(os.path.join(root, "metrics.db"))
    m.execute(
        "CREATE TABLE event (id INTEGER PRIMARY KEY, ts_ms INTEGER NOT NULL, dur_ms INTEGER, daemon TEXT NOT NULL,"
        " build TEXT NOT NULL, session_id TEXT, root_id TEXT, transcript_id TEXT, turn_id TEXT, round INTEGER,"
        " kind TEXT NOT NULL, name TEXT, outcome TEXT, n1 INTEGER, n2 INTEGER, n3 INTEGER, attrs TEXT)"
    )
    q, d = "qwen4/qwen4-35b-a3b", "darwin/darwin-180b"
    # A: eos with a commit -> solved; edit failed twice in a row; one read repeated.
    turn(m, "s1", "x1", "tA", T0 + 1000, T0 + 2000, "prompt", "eos", 5, 6, 3, 1000, q, [
        ("edit", "failed", 0), ("edit", "failed", 0), ("edit", "ok", 1),
        ("read", "ok", 0), ("read", "ok", 0), ("bash", "ok", 0),
    ])
    # B: wall; the commit comes before the last edit; one read made three times.
    turn(m, "s1", "x1", "tB", T0 + 3000, T0 + 4000, "wake", "wall", 2, 4, 0, 500, q, [
        ("edit", "ok", 1), ("read", "ok", 0), ("read", "ok", 0), ("read", "ok", 0),
    ])
    # C: failed; bash failed twice in a row; a write and no commit.
    turn(m, "s2", "x2", "tC", T0 + 5000, T0 + 6000, "message", "failed", 1, 2, 2, 300, d, [
        ("bash", "failed", 0), ("bash", "failed", 0),
    ])
    # D: no turn id and no model name -> the session's model; no transcript.
    event(m, T0 + 7000, "turn.end", "s2", None, None, "", "eos", 0,
          {"door": "nag", "rounds": 0, "tool_calls": 0, "tool_errors": 0})
    # E: outside a 30-day window; an edit, a transcript, no commit.
    turn(m, "s3", "x3", "tE", UNTIL - 40 * DAY - 1000, UNTIL - 40 * DAY, "prompt", "eos", 1, 1, 0, 50,
         "glm-coding/glm-5.4", [("edit", "ok", 1)])
    event(m, T0 + 1500, "context.claim", "s1", None, "tA", None, "slapped", attrs={"snippet": MARK})
    event(m, T0 + 2500, "compaction", "s1", outcome="ok")
    event(m, T0 + 5500, "compaction", "s2", outcome="ok")
    event(m, T0 + 6500, "compaction", "s2", outcome="failed")
    m.commit()

    p = sqlite3.connect(os.path.join(root, "projects", "p1.db"))
    p.execute("CREATE TABLE transcript (id TEXT PRIMARY KEY, session_id TEXT NOT NULL)")
    p.execute(
        "CREATE TABLE transcript_item (transcript_id TEXT, seq INTEGER, item_id TEXT, kind TEXT,"
        " item_json TEXT, created_at INTEGER, PRIMARY KEY (transcript_id, seq))"
    )
    p.execute("INSERT INTO transcript VALUES ('x1', 's1'), ('x2', 's2'), ('x3', 's3')")
    x1 = Items(p, "x1")
    x1.add(T0 + 1001, "user", {"type": "user", "parts": [MARK]})
    x1.call(T0 + 1100, [("c1", "edit", {"path": MARK}), ("c2", "edit", {"path": MARK}), ("c3", "edit", {"path": MARK})])
    x1.result(T0 + 1101, "c1", "edit", "failed")
    x1.result(T0 + 1102, "c2", "edit", "failed")
    x1.result(T0 + 1103, "c3", "edit", "ok", edits=True)
    x1.call(T0 + 1200, [
        ("c4", "read", {"path": MARK, "offset": 1}),
        ("c5", "read", {"offset": 1, "path": MARK}),
        ("c6", "bash", {"command": f"git commit -m {MARK}"}),
    ])
    x1.result(T0 + 1201, "c4", "read", "ok")
    x1.result(T0 + 1202, "c5", "read", "ok")
    x1.result(T0 + 1203, "c6", "bash", "ok")
    x1.call(T0 + 3100, [("c7", "bash", {"command": f"git -C /r commit -m {MARK}"})])
    x1.result(T0 + 3101, "c7", "bash", "ok")
    x1.call(T0 + 3200, [("c8", "edit", {"path": "b"})])
    x1.result(T0 + 3201, "c8", "edit", "ok", edits=True)
    x1.call(T0 + 3300, [("c9", "read", '{"path": "b"}'), ("c10", "read", '{ "path":"b" }'), ("c11", "read", {"path": "b"})])
    for c in ("c9", "c10", "c11"):
        x1.result(T0 + 3301, c, "read", "ok")
    x2 = Items(p, "x2")
    x2.call(T0 + 5100, [("c12", "write", {"path": MARK, "content": MARK}), ("c13", "bash", {"command": MARK})])
    x2.result(T0 + 5101, "c12", "write", "ok")
    x2.result(T0 + 5102, "c13", "bash", "failed")
    x3 = Items(p, "x3")
    x3.call(UNTIL - 40 * DAY - 900, [("c14", "read", {"path": MARK})])
    x3.result(UNTIL - 40 * DAY - 899, "c14", "read", "ok")
    p.commit()
    for db in (s, m, p):
        db.close()


class HarnessMetrics(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        build(cls.tmp.name)
        hm.PER_TOOL_MIN_CALLS = 1
        cls.out = os.path.join(cls.tmp.name, "out.json")
        hm.main(["--store", cls.tmp.name, "--until", str(UNTIL), "--window", "30d", "--window", "all", "-o", cls.out])
        with open(cls.out) as f:
            cls.raw = f.read()
        cls.snap = json.loads(cls.raw)
        cls.w = cls.snap["windows"]["30d"]
        cls.all = cls.w["groups"]["all"]["all"]

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_no_text_leaves_the_store(self):
        self.assertNotIn(MARK, self.raw)
        for tid in ("tA", "tB", "tC", "s1", "s2", "x1", "x2"):
            self.assertNotIn(f'"{tid}"', self.raw)

    def test_window(self):
        self.assertEqual(self.w["coverage"]["turns"], 4)
        self.assertEqual(self.snap["windows"]["all"]["coverage"]["turns"], 5)
        self.assertEqual(self.w["coverage"]["turns_with_transcript"], 3)

    def test_turn_counts(self):
        a = self.all
        self.assertEqual(a["outcomes"], {"eos": 2, "wall": 1, "failed": 1})
        self.assertEqual(a["tool_calls_per_turn"], 3.0)  # (6+4+2+0)/4
        self.assertEqual(a["rounds_per_turn"], 2.0)  # (5+2+1+0)/4
        self.assertEqual(a["tool_errors_per_turn"], 1.25)  # (3+0+2+0)/4
        self.assertEqual(a["turns_ge3_tool_errors"], 1)
        self.assertEqual(a["turns_zero_tool_errors"], 2)
        self.assertEqual(a["bad_end_rate"], 0.5)
        self.assertEqual(a["output_tokens_per_turn"], 450.0)  # (1000+500+300+0)/4

    def test_tool_errors(self):
        a = self.all
        self.assertEqual(a["tool_call_events"], 12)
        self.assertEqual(a["tool_failed_rate"], 0.3333)  # 4/12
        self.assertEqual(a["per_tool"]["edit"], {"calls": 4, "failed": 2, "failed_rate": 0.5})
        self.assertEqual(a["per_tool"]["read"], {"calls": 5, "failed": 0, "failed_rate": 0.0})
        self.assertEqual(a["per_tool"]["bash"], {"calls": 3, "failed": 2, "failed_rate": 0.6667})
        self.assertEqual(a["adjacent_same_tool_failed_pairs"], 2)  # edit,edit in A; bash,bash in C
        self.assertEqual(a["turns_with_adjacent_failed_pair"], 2)

    def test_walls_and_solved(self):
        a = self.all
        self.assertEqual(a["wall_turns"], 1)
        self.assertEqual(a["wall_turns_with_edits"], 1)
        self.assertEqual(a["wall_turns_with_uncommitted_edits"], 1)  # B edits after its commit
        self.assertEqual(a["solved_turns"], 1)  # A; B committed but hit the wall
        self.assertEqual(a["output_tokens_per_solved_turn"], 1000.0)
        self.assertEqual(a["tool_calls_per_solved_turn"], 6.0)

    def test_rereads(self):
        a = self.all
        self.assertEqual(a["reread_extra_calls"], 3)  # A: 1, B: 2
        self.assertEqual(a["reread_extra_per_turn"], 1.0)  # 3 over A, B, C
        self.assertEqual(a["turns_with_reread"], 2)
        self.assertEqual(a["turns_with_reread_loop"], 1)
        self.assertEqual(a["reread_loop_rate"], 0.3333)
        self.assertEqual(a["path_reread_extra_per_turn"], 1.0)
        self.assertEqual(a["worst_reread_turns"][0]["extra"], 2)

    def test_claims(self):
        self.assertEqual(self.all["context_claims"], {"slapped": 1})

    def test_sessions(self):
        s = self.all["session"]
        self.assertEqual(s["sessions"], 2)
        self.assertEqual(s["compactions"], 3)
        self.assertEqual(s["compactions_failed"], 1)
        self.assertEqual(s["compactions_per_session"], 1.5)
        self.assertEqual(s["sessions_edited"], 2)
        self.assertEqual(s["sessions_edited_never_committed"], 1)  # s2
        self.assertEqual(s["last_turn_outcomes"], {"wall": 1, "eos": 1})

    def test_session_with_only_a_metrics_edit_counts(self):
        s = self.snap["windows"]["all"]["groups"]["all"]["all"]["session"]
        self.assertEqual(s["sessions_edited"], 3)
        self.assertEqual(s["sessions_edited_never_committed"], 2)  # s2, s3

    def test_groups(self):
        g = self.w["groups"]
        self.assertEqual(set(g["family"]), {"qwen4", "darwin"})
        self.assertEqual(g["family"]["qwen4"]["turns"], 2)
        self.assertEqual(g["family"]["darwin"]["turns"], 2)  # D takes the session's model
        self.assertEqual(g["family_work"]["qwen4"]["turns"], 1)
        self.assertEqual(g["family_work"]["darwin"]["outcomes"], {"failed": 1})
        self.assertEqual(g["role"]["coder"]["session"]["sessions"], 1)
        self.assertEqual(g["door"]["wake"]["wall_turns"], 1)
        self.assertEqual(g["family"]["darwin"]["session"]["edited_never_committed_rate"], 1.0)
        self.assertIn("glm", self.snap["windows"]["all"]["groups"]["family"])

    def test_family(self):
        for model, fam in [
            ("qwen4/qwen4-35b-a3b", "qwen4"), ("darwin-fork-l1/darwin", "darwin"), ("darwin-180b", "darwin"),
            ("deepseek41/deepseek-v4.1-flash", "deepseek41"), ("mia/DeepSeek-V4.1-Flash-1214", "mia"),
            ("kimi-code-global/k3.1-pro", "kimi"), ("glm-coding/glm-5.4", "glm"),
            ("deepseek/deepseek-flash", "deepseek"), ("qwen-3.8-flash-next", "qwen3.8"), ("", "unknown"),
        ]:
            self.assertEqual(hm.family(model), fam, model)

    def test_store_opened_read_only(self):
        with self.assertRaises(sqlite3.OperationalError):
            hm.ro(os.path.join(self.tmp.name, "metrics.db")).execute("CREATE TABLE x (a)")


if __name__ == "__main__":
    unittest.main()
