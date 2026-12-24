#!/usr/bin/env python3
"""Recording proxy between a letibot rollout and the trainer's sampler.

    proxy.py --listen 127.0.0.1:8300 --upstream http://127.0.0.1:8000 --records DIR
             [--kind vllm|llamacpp] [--sampling JSON] [--chat-template-kwargs JSON] [--model NAME]

Each chat completion is sent upstream asking for the sampled token ids and their logprobs, and the
answer letibot sees has those fields taken out again. One JSON line per model call goes to
DIR/<session>.jsonl, the session being the request's X-Session-Id (letibot sends it on a door with
`hosting = "self"`). The trainer learns from these ids, never from letibot's own re-tokenization.

`--sampling` overrides the request's sampling (the trainer's policy must be what was sampled).
`POST /_proxy/model {"model": NAME}` switches the model name sent upstream: in vLLM an adapter
version is a model name. Everything that is not a chat completion is passed through.
"""
import argparse
import hashlib
import http.client
import http.server
import json
import math
import os
import sys
import threading
import time
import urllib.parse

STRIP_TOP = ("prompt_token_ids", "prompt_text")
STRIP_CHOICE = ("token_ids", "weight_versions")
HOP = {"connection", "keep-alive", "transfer-encoding", "content-length", "host", "accept-encoding"}


def seed_for(session, call):
    """A seed per model call, fixed by the session and the call's index."""
    h = hashlib.sha256(f"{session}:{call}".encode()).digest()
    return int.from_bytes(h[:4], "little") & 0x7FFFFFFF


class Recorder:
    """Appends one record per model call to <dir>/<session>.jsonl and counts calls per session."""

    def __init__(self, root):
        self.root = root
        self.lock = threading.Lock()
        self.calls = {}
        os.makedirs(root, exist_ok=True)

    def next_call(self, session):
        with self.lock:
            n = self.calls.get(session)
            if n is None:
                n = count_lines(self.path(session))
            self.calls[session] = n + 1
            return n

    def path(self, session):
        safe = "".join(c if c.isalnum() or c in "-_." else "_" for c in session) or "_"
        return os.path.join(self.root, f"{safe}.jsonl")

    def write(self, rec):
        line = json.dumps(rec, separators=(",", ":")) + "\n"
        with self.lock, open(self.path(rec["session"]), "a") as f:
            f.write(line)


def count_lines(path):
    try:
        with open(path) as f:
            return sum(1 for _ in f)
    except FileNotFoundError:
        return 0


class Capture:
    """What one call's answer carried: the ids and logprobs the sampler produced."""

    def __init__(self, kind):
        self.kind = kind
        self.prompt_ids = None
        self.ids = []
        self.logprobs = []
        self.lp_ids = []
        self.finish = None
        self.text = []
        self.tool_calls = {}
        self.usage = None
        self.model = None

    def take(self, obj, stream):
        """Record what `obj` carries and strip the capture fields from it, in place."""
        if not isinstance(obj, dict):
            return
        self.model = obj.get("model", self.model)
        if obj.get("usage"):
            self.usage = obj["usage"]
        if obj.get("prompt_token_ids") is not None:
            self.prompt_ids = list(obj["prompt_token_ids"])
        for k in STRIP_TOP:
            obj.pop(k, None)
        for ch in obj.get("choices") or []:
            if ch.get("token_ids") is not None:
                self.ids.extend(ch["token_ids"])
            for k in STRIP_CHOICE:
                ch.pop(k, None)
            lp = ch.pop("logprobs", None)
            for entry in (lp or {}).get("content") or []:
                self.logprobs.append(entry.get("logprob"))
                # llama.cpp names the id; vLLM with --return-tokens-as-token-ids spells it in `token`.
                tid = entry.get("id")
                tok = entry.get("token")
                if tid is None and isinstance(tok, str) and tok.startswith("token_id:"):
                    tid = int(tok[len("token_id:") :])
                self.lp_ids.append(tid)
            if self.kind == "llamacpp" and ch.get("tokens") is not None:
                ch.pop("tokens")
            if ch.get("finish_reason"):
                self.finish = ch["finish_reason"]
            msg = ch.get("delta") if stream else ch.get("message")
            if isinstance(msg, dict):
                if msg.get("content"):
                    self.text.append(msg["content"])
                for tc in msg.get("tool_calls") or []:
                    i = tc.get("index", len(self.tool_calls))
                    slot = self.tool_calls.setdefault(i, {"name": "", "arguments": ""})
                    fn = tc.get("function") or {}
                    slot["name"] += fn.get("name") or ""
                    slot["arguments"] += fn.get("arguments") or ""
        if self.kind == "llamacpp" and obj.get("tokens") is not None:
            self.ids.extend(obj.pop("tokens"))

    def completion_ids(self):
        if self.ids:
            return self.ids
        if self.lp_ids and all(t is not None for t in self.lp_ids):
            return list(self.lp_ids)
        return []

    def record(self, session, call, model, seed, started):
        ids = self.completion_ids()
        problems = []
        if self.prompt_ids is None:
            problems.append("no prompt ids")
        if not ids:
            problems.append("no completion ids")
        if len(self.logprobs) != len(ids):
            problems.append(f"{len(self.logprobs)} logprobs for {len(ids)} tokens")
        if any(lp is None or not math.isfinite(lp) for lp in self.logprobs):
            problems.append("a logprob is missing or not finite")
        if self.lp_ids and ids and any(a is not None and a != b for a, b in zip(self.lp_ids, ids)):
            problems.append("logprob ids disagree with token ids")
        return {
            "session": session,
            "call": call,
            "ts": time.time(),
            "ms": int((time.monotonic() - started) * 1000),
            "model": model,
            "served_model": self.model,
            "seed": seed,
            "prompt_token_ids": self.prompt_ids or [],
            "completion_token_ids": ids,
            "logprobs": [lp if lp is not None and math.isfinite(lp) else None for lp in self.logprobs],
            "finish_reason": self.finish,
            "text": "".join(self.text),
            "tool_calls": [self.tool_calls[k] for k in sorted(self.tool_calls)],
            "usage": self.usage,
            "capture_ok": not problems,
            "problems": problems,
        }


class Config:
    def __init__(self, upstream, records, kind="vllm", sampling=None, kwargs=None, model=None, model_fn=None):
        u = urllib.parse.urlsplit(upstream)
        self.scheme, self.host, self.port = u.scheme, u.hostname, u.port or (443 if u.scheme == "https" else 80)
        self.base = u.path.rstrip("/")
        self.kind = kind
        self.sampling = sampling or {}
        self.kwargs = kwargs or {}
        self.model = model
        # In-process, the trainer's rollout loop names the current adapter version per call.
        self.model_fn = model_fn
        self.model_lock = threading.Lock()
        self.recorder = Recorder(records)

    def connect(self):
        cls = http.client.HTTPSConnection if self.scheme == "https" else http.client.HTTPConnection
        return cls(self.host, self.port, timeout=3600)

    def current_model(self):
        if self.model_fn is not None:
            return self.model_fn()
        with self.model_lock:
            return self.model


def rewrite(body, cfg, session, call):
    """The request as the sampler gets it: capture on, the training policy's sampling."""
    body = dict(body)
    model = cfg.current_model()
    if model:
        body["model"] = model
    if cfg.kind == "vllm":
        body["return_token_ids"] = True
        body["logprobs"] = True
        body["top_logprobs"] = 0
    else:
        body["return_tokens"] = True
        body["logprobs"] = True
        body["top_logprobs"] = 0
    body.update(cfg.sampling)
    if cfg.kwargs:
        kw = dict(body.get("chat_template_kwargs") or {})
        kw.update(cfg.kwargs)
        body["chat_template_kwargs"] = kw
    seed = body.get("seed")
    if seed is None:
        seed = seed_for(session, call)
        body["seed"] = seed
    if body.get("stream"):
        opts = dict(body.get("stream_options") or {})
        opts["include_usage"] = True
        body["stream_options"] = opts
    return body, body.get("model"), seed


def llamacpp_prompt_ids(cfg, body):
    """llama.cpp's chat answer has no prompt ids: render the template and tokenize it."""
    conn = cfg.connect()
    try:
        tmpl = {k: body[k] for k in ("messages", "tools", "chat_template_kwargs") if k in body}
        conn.request("POST", cfg.base + "/apply-template", json.dumps(tmpl), {"Content-Type": "application/json"})
        prompt = json.loads(conn.getresponse().read())["prompt"]
        conn.request(
            "POST",
            cfg.base + "/tokenize",
            json.dumps({"content": prompt, "add_special": True, "parse_special": True}),
            {"Content-Type": "application/json"},
        )
        return json.loads(conn.getresponse().read())["tokens"]
    finally:
        conn.close()


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    cfg: Config = None

    def log_message(self, fmt, *args):
        pass

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else b""

    def reply(self, status, obj):
        data = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/_proxy/health":
            return self.reply(200, {"ok": True, "model": self.cfg.current_model()})
        self.passthrough(b"")

    def do_POST(self):
        raw = self.body()
        if self.path == "/_proxy/model":
            try:
                model = json.loads(raw)["model"]
            except (ValueError, KeyError, TypeError):
                return self.reply(400, {"error": 'want {"model": NAME}'})
            with self.cfg.model_lock:
                self.cfg.model = model
            return self.reply(200, {"model": model})
        if self.path.rstrip("/").endswith("/chat/completions"):
            try:
                body = json.loads(raw)
            except ValueError:
                return self.passthrough(raw)
            return self.chat(body)
        self.passthrough(raw)

    def forward_headers(self):
        return {k: v for k, v in self.headers.items() if k.lower() not in HOP}

    def upstream_path(self):
        return self.cfg.base + self.path if not self.path.startswith(self.cfg.base + "/") else self.path

    def passthrough(self, raw):
        conn = self.cfg.connect()
        try:
            conn.request(self.command, self.upstream_path(), raw or None, self.forward_headers())
            resp = conn.getresponse()
            data = resp.read()
        except OSError as e:
            return self.reply(502, {"error": f"upstream: {e}"})
        finally:
            conn.close()
        self.send_response(resp.status)
        for k, v in resp.getheaders():
            if k.lower() not in HOP:
                self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def chat(self, body):
        cfg = self.cfg
        session = self.headers.get("X-Session-Id") or "_"
        call = cfg.recorder.next_call(session)
        started = time.monotonic()
        body, model, seed = rewrite(body, cfg, session, call)
        cap = Capture(cfg.kind)
        if cfg.kind == "llamacpp":
            try:
                cap.prompt_ids = llamacpp_prompt_ids(cfg, body)
            except (OSError, ValueError, KeyError):
                cap.prompt_ids = None
        stream = bool(body.get("stream"))
        conn = cfg.connect()
        try:
            headers = self.forward_headers()
            headers["Content-Type"] = "application/json"
            conn.request("POST", self.upstream_path(), json.dumps(body), headers)
            resp = conn.getresponse()
        except OSError as e:
            conn.close()
            rec = cap.record(session, call, model, seed, started)
            rec.update(capture_ok=False, problems=[f"upstream: {e}"], status=502)
            cfg.recorder.write(rec)
            return self.reply(502, {"error": f"upstream: {e}"})
        try:
            ctype = resp.getheader("Content-Type", "")
            if resp.status != 200:
                data = resp.read()
                self.send_response(resp.status)
                self.send_header("Content-Type", ctype or "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                rec = cap.record(session, call, model, seed, started)
                rec.update(capture_ok=False, problems=[f"upstream status {resp.status}"], status=resp.status)
                cfg.recorder.write(rec)
                return
            written = []

            # Recorded before letibot reads the end of the answer: a runner that reads the records
            # once the session exits must find the last call there.
            def done():
                if not written:
                    rec = cap.record(session, call, model, seed, started)
                    rec["status"] = 200
                    cfg.recorder.write(rec)
                    written.append(rec)

            if stream and "event-stream" in ctype:
                self.relay_stream(resp, cap, done)
            else:
                obj = json.loads(resp.read())
                cap.take(obj, stream=False)
                done()
                self.reply(200, obj)
        except (OSError, ValueError) as e:
            if not written:
                rec = cap.record(session, call, model, seed, started)
                rec.update(capture_ok=False, problems=[f"relay: {e}"], status=resp.status)
                cfg.recorder.write(rec)
        finally:
            conn.close()

    def relay_stream(self, resp, cap, done):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def send(data):
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()

        while True:
            line = resp.readline()
            if not line:
                break
            text = line.decode("utf-8", "replace")
            if text.startswith("data:"):
                payload = text[5:].strip()
                if payload == "[DONE]":
                    done()
                elif payload:
                    try:
                        obj = json.loads(payload)
                    except ValueError:
                        send(line)
                        continue
                    cap.take(obj, stream=True)
                    line = ("data: " + json.dumps(obj, separators=(",", ":")) + "\n").encode()
            send(line)
        done()
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


def serve(listen, cfg):
    host, port = listen.rsplit(":", 1)
    handler = type("BoundHandler", (Handler,), {"cfg": cfg})
    server = http.server.ThreadingHTTPServer((host, int(port)), handler)
    server.daemon_threads = True
    return server


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--listen", default="127.0.0.1:8300")
    ap.add_argument("--upstream", required=True, help="the sampler's base URL, e.g. http://127.0.0.1:8000")
    ap.add_argument("--records", required=True, help="directory for <session>.jsonl records")
    ap.add_argument("--kind", choices=("vllm", "llamacpp"), default="vllm")
    ap.add_argument("--sampling", default="{}", help="JSON object that overrides each request's sampling")
    ap.add_argument("--chat-template-kwargs", default="{}", help="JSON merged into chat_template_kwargs")
    ap.add_argument("--model", help="model name sent upstream (an adapter version under vLLM)")
    a = ap.parse_args(argv)
    cfg = Config(a.upstream, a.records, a.kind, json.loads(a.sampling), json.loads(a.chat_template_kwargs), a.model)
    server = serve(a.listen, cfg)
    print(f"proxy {a.listen} -> {a.upstream} ({a.kind}), records in {a.records}", file=sys.stderr, flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
