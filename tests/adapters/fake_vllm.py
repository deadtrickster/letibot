"""A fake vLLM chat server for the adapter tests: token ids and logprobs the way vLLM sends them.

Each reply is scripted: prose, or one tool call. Every request is kept for the test to read. Token
ids are made up: the prompt's are its message count and length, the completion's count up from 1000.
"""
import http.server
import json
import threading


class FakeVllm:
    def __init__(self, script=None):
        self.requests = []
        self.script = script or (lambda n, body: {"content": f"answer {n}"})
        handler = type("H", (_Handler,), {"fake": self})
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def reply_tokens(n, said):
    text = said.get("content") or json.dumps(said.get("tool_call"))
    pieces = [text[i : i + 4] for i in range(0, len(text), 4)] or [""]
    ids = [1000 + 10 * n + i for i in range(len(pieces))]
    return pieces, ids


class _Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    fake = None

    def log_message(self, *a):
        pass

    def do_GET(self):
        data = json.dumps({"data": [{"id": "fake"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        n = len(self.fake.requests)
        self.fake.requests.append({"body": body, "headers": dict(self.headers)})
        said = self.fake.script(n, body)
        pieces, ids = reply_tokens(n, said)
        prompt_ids = [len(body.get("messages") or []), sum(len(json.dumps(m)) for m in body.get("messages") or [])]
        want_ids = body.get("return_token_ids")
        want_lp = body.get("logprobs")
        finish = "tool_calls" if said.get("tool_call") else "stop"
        usage = {"prompt_tokens": len(prompt_ids), "completion_tokens": len(ids), "total_tokens": len(ids) + 2}
        if not body.get("stream"):
            msg = {"role": "assistant", "content": said.get("content")}
            if said.get("tool_call"):
                tc = said["tool_call"]
                msg["tool_calls"] = [{"id": "c0", "type": "function",
                                      "function": {"name": tc["name"], "arguments": json.dumps(tc["arguments"])}}]
            choice = {"index": 0, "message": msg, "finish_reason": finish}
            if want_ids:
                choice["token_ids"] = ids
            if want_lp:
                choice["logprobs"] = {"content": [{"token": p, "logprob": -0.5} for p in pieces]}
            out = {"id": "x", "model": body.get("model"), "choices": [choice], "usage": usage}
            if want_ids:
                out["prompt_token_ids"] = prompt_ids
            data = json.dumps(out).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        chunks = []
        for i, (p, tid) in enumerate(zip(pieces, ids)):
            if said.get("tool_call"):
                tc = said["tool_call"]
                delta = {"tool_calls": [{"index": 0, "id": "c0", "type": "function",
                                         "function": {"name": tc["name"], "arguments": json.dumps(tc["arguments"])}}]} \
                    if i == 0 else {}
            else:
                delta = {"content": p}
            ch = {"index": 0, "delta": delta, "finish_reason": None}
            if want_ids:
                ch["token_ids"] = [tid]
            if want_lp:
                ch["logprobs"] = {"content": [{"token": p, "logprob": -0.25}]}
            c = {"id": "x", "model": body.get("model"), "choices": [ch]}
            if i == 0 and want_ids:
                c["prompt_token_ids"] = prompt_ids
            chunks.append(c)
        chunks.append({"id": "x", "model": body.get("model"), "choices": [{"index": 0, "delta": {},
                                                                            "finish_reason": finish}]})
        chunks.append({"id": "x", "model": body.get("model"), "choices": [], "usage": usage})
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        for c in chunks:
            data = f"data: {json.dumps(c)}\n\n".encode()
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
        data = b"data: [DONE]\n\n"
        self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n0\r\n\r\n")
        self.wfile.flush()
