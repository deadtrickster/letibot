"""The recording proxy against a fake vLLM: what is recorded, and what letibot gets back."""
import http.client
import json
import os
import sys
import tempfile
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts", "adapters"))
import capture
import proxy
from fake_vllm import FakeVllm

SAMPLING = {"temperature": 0.8, "top_p": 1.0, "top_k": -1, "repetition_penalty": 1.0}


class ProxyTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.records = os.path.join(self.tmp.name, "records")
        self.fake = FakeVllm(
            lambda n, body: {"tool_call": {"name": "bash", "arguments": {"command": "ls"}}} if n == 0
            else {"content": "all done here"}
        )
        self.cfg = proxy.Config(self.fake.url, self.records, "vllm", SAMPLING, {"enable_thinking": False},
                                model="policy-v0")
        self.server = proxy.serve("127.0.0.1:0", self.cfg)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.port = self.server.server_address[1]

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.fake.close()
        self.tmp.cleanup()

    def post(self, path, body, session="r-test"):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        conn.request("POST", path, json.dumps(body), {"Content-Type": "application/json", "X-Session-Id": session})
        resp = conn.getresponse()
        data = resp.read()
        conn.close()
        return resp, data

    def ask(self, stream, session="r-test", **extra):
        body = {"model": "qwen4-rollout", "messages": [{"role": "user", "content": "hi"}], "stream": stream,
                "temperature": 0.3, "top_p": 0.9}
        body.update(extra)
        return self.post("/v1/chat/completions", body, session)

    def test_a_streamed_call_is_recorded_and_letibot_sees_no_capture_fields(self):
        resp, data = self.ask(True)
        self.assertEqual(resp.status, 200)
        text = data.decode()
        self.assertNotIn("token_ids", text)
        self.assertNotIn("logprobs", text)
        self.assertIn('"name": "bash"'.replace(" ", ""), text.replace(" ", ""))
        self.assertTrue(text.rstrip().endswith("data: [DONE]"))
        recs = capture.load_records(capture.records_path(self.records, "r-test"))
        self.assertEqual(len(recs), 1)
        r = recs[0]
        self.assertTrue(r["capture_ok"], r["problems"])
        self.assertEqual(r["call"], 0)
        self.assertEqual(r["prompt_token_ids"], [1, len(json.dumps({"role": "user", "content": "hi"}))])
        self.assertEqual(len(r["completion_token_ids"]), len(r["logprobs"]))
        self.assertEqual(r["completion_token_ids"][0], 1000)
        self.assertEqual(r["finish_reason"], "tool_calls")
        self.assertEqual(r["tool_calls"], [{"name": "bash", "arguments": '{"command": "ls"}'}])
        self.assertEqual(r["model"], "policy-v0")

    def test_the_sampler_gets_capture_on_and_the_training_policy(self):
        self.ask(True)
        sent = self.fake.requests[0]["body"]
        self.assertTrue(sent["return_token_ids"])
        self.assertTrue(sent["logprobs"])
        self.assertEqual(sent["model"], "policy-v0")
        self.assertEqual(sent["temperature"], 0.8)
        self.assertEqual(sent["top_p"], 1.0)
        self.assertEqual(sent["chat_template_kwargs"], {"enable_thinking": False})
        self.assertEqual(sent["seed"], proxy.seed_for("r-test", 0))
        self.assertTrue(sent["stream_options"]["include_usage"])

    def test_calls_are_numbered_per_session_and_a_given_seed_is_kept(self):
        self.ask(True)
        self.ask(False)
        self.ask(True, session="r-other", seed=7)
        recs = capture.load_records(capture.records_path(self.records, "r-test"))
        self.assertEqual([r["call"] for r in recs], [0, 1])
        self.assertTrue(recs[1]["capture_ok"], recs[1]["problems"])
        self.assertEqual(recs[1]["text"], "all done here")
        other = capture.load_records(capture.records_path(self.records, "r-other"))
        self.assertEqual(other[0]["call"], 0)
        self.assertEqual(other[0]["seed"], 7)

    def test_a_plain_answer_has_its_capture_fields_stripped(self):
        self.ask(True)
        _, data = self.ask(False)
        obj = json.loads(data)
        self.assertNotIn("prompt_token_ids", obj)
        self.assertNotIn("token_ids", obj["choices"][0])
        self.assertNotIn("logprobs", obj["choices"][0])
        self.assertEqual(obj["choices"][0]["message"]["content"], "all done here")

    def test_the_model_can_be_switched_and_other_paths_pass_through(self):
        resp, _ = self.post("/_proxy/model", {"model": "policy-v3"})
        self.assertEqual(resp.status, 200)
        self.ask(False)
        self.assertEqual(self.fake.requests[-1]["body"]["model"], "policy-v3")
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        conn.request("GET", "/v1/models")
        self.assertEqual(json.loads(conn.getresponse().read())["data"][0]["id"], "fake")
        conn.close()

    def test_a_model_fn_names_the_model_per_call(self):
        versions = iter(["policy-v1", "policy-v2"])
        self.cfg.model_fn = lambda: next(versions)
        self.ask(True)
        self.ask(True)
        self.assertEqual([r["body"]["model"] for r in self.fake.requests], ["policy-v1", "policy-v2"])

    def test_turns_come_from_the_records(self):
        self.ask(True)
        self.ask(True)
        recs = capture.load_records(capture.records_path(self.records, "r-test"))
        ts = capture.turns(recs)
        self.assertEqual(len(ts), 2)
        self.assertEqual(ts[0]["output_log_probs"], [-0.25] * len(ts[0]["output_ids"]))
        self.assertEqual(ts[0]["output_mask"], [1] * len(ts[0]["output_ids"]))


if __name__ == "__main__":
    unittest.main()
