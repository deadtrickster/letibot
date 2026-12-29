"""Run harnessd in a scratch home against a scripted model, and keep the requests it sends.

The scripted model plays a list of turns; harnessd renders the head, the tool definitions and every
tool result, so a prefix is production's own bytes. Nothing reaches a model server, and the scratch
home keeps the operator's files, keys and notes out of the capture.
"""
import http.server
import json
import os
import subprocess
import threading

# The production [provider.qwen4] fields, with the scripted model as its url.
PROVIDER = """[provider.qwen4]
priority = "batch"
protocol = "chat-completions"
url = "http://127.0.0.1:{port}/v1/chat/completions"
model = "qwen4-35b-a3b"
effort = "budget"
hosting = "self"
window = 262144
"""


class CaptureError(RuntimeError):
    """harnessd did not play the script."""


def put(root, name, text):
    path = os.path.join(root, name)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


class Mock(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def reply(self, ctype, body):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply("application/json", b'{"object":"list","data":[{"id":"qwen4-35b-a3b","object":"model"}]}')

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        s = self.server
        delta, finish = {"content": "ok"}, "stop"
        # A one-token request only warms the server's cache; it is not a turn.
        if body.get("tools") and body.get("max_tokens") != 1:
            with s.lock:
                s.requests.append(body)
                i, s.at = s.at, s.at + 1
            if i < len(s.script):
                step = s.script[i]
                for name, text in (step.get("before") or {}).items():
                    put(s.ws, name, text)
                if "say" in step:
                    delta = {"content": step["say"]}
                else:
                    delta = {"tool_calls": [{"index": 0, "id": f"call_{i}", "type": "function", "function": {
                        "name": step["tool"], "arguments": json.dumps(step["args"], ensure_ascii=False)}}]}
                    finish = "tool_calls"
                if step.get("think"):
                    delta["reasoning_content"] = step["think"]
        base = {"id": "c", "object": "chat.completion.chunk", "model": body.get("model")}
        out = ""
        for d, f in (({"role": "assistant", **delta}, None), ({}, finish)):
            out += "data: " + json.dumps({**base, "choices": [{"index": 0, "delta": d, "finish_reason": f}]}) + "\n\n"
        out += "data: " + json.dumps({**base, "choices": [], "usage": {
            "prompt_tokens": 1000, "completion_tokens": 10, "total_tokens": 1010}}) + "\n\ndata: [DONE]\n\n"
        self.reply("text/event-stream", out.encode())


def play(harnessd, root, files, turns, timeout=300):
    """Play `turns` ([{user, steps}]) over a new workspace of `files`; return the request that follows
    the last step. A step is {tool, args, think?, before?: {path: text}} or {say}."""
    root = os.path.abspath(root)
    ws, conf, run = os.path.join(root, "home", "project"), os.path.join(root, "config", "letibot"), os.path.join(root, "run")
    for d in (ws, conf, run):
        os.makedirs(d)
    os.chmod(run, 0o700)
    for name, text in files.items():
        put(ws, name, text)
    genv = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null"}
    for k in ("AUTHOR", "COMMITTER"):
        genv.update({f"GIT_{k}_NAME": "eval", f"GIT_{k}_EMAIL": "eval@localhost"})
    for argv in (["init", "-q", "-b", "main"], ["add", "-A"], ["commit", "-q", "-m", "start"]):
        subprocess.run(["git", *argv], cwd=ws, env=genv, check=True)

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Mock)
    srv.lock, srv.requests, srv.at, srv.ws = threading.Lock(), [], 0, ws
    srv.script = [s for t in turns for s in t["steps"]]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    put(conf, "providers.toml", PROVIDER.format(port=srv.server_port))
    put(conf, "permission.json", '{"bash": {"*": "allow"}, "edit": "allow", "write": "allow"}\n')
    env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8", "HOME": os.path.join(root, "home"),
           "XDG_CONFIG_HOME": os.path.join(root, "config"), "XDG_DATA_HOME": os.path.join(root, "data"),
           "XDG_CACHE_HOME": os.path.join(root, "cache"), "XDG_STATE_HOME": os.path.join(root, "state"),
           "XDG_RUNTIME_DIR": run, "CUDA_VISIBLE_DEVICES": ""}
    argv = ["systemd-run", "--user", "--scope", "-p", "Delegate=yes", "--quiet", "--",
            "env", "-i", *[f"{k}={v}" for k, v in env.items()],
            harnessd, "--socket", os.path.join(root, "d.sock"), "--store", os.path.join(root, "sessions.db"),
            "--workspace", ws, "--session", "s-1798500000000000001", "--title", "project work", "--role", "leticode",
            "--bash", "--provider", "qwen4", "--mode", "allow-all", "--no-queue", "--stall-rounds", "0",
            "--one-shot-budget", "4m"]
    for t in turns:
        argv += ["--prompt", t["user"]]
    try:
        with open(os.path.join(root, "harnessd.log"), "w") as log:
            subprocess.run(argv, cwd=ws, stdin=subprocess.DEVNULL, stdout=log, stderr=log, timeout=timeout, check=False)
    finally:
        srv.shutdown()
        srv.server_close()
    if len(srv.requests) <= len(srv.script):
        raise CaptureError(f"{len(srv.requests)} request(s) for {len(srv.script)} step(s); see {root}/harnessd.log")
    return srv.requests[len(srv.script)]
