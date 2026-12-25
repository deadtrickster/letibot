#!/usr/bin/env python3
"""Adapter mirror for a vLLM on another box, pulled by the vLLM box.

    lora_sync.py serve --listen 127.0.0.1:8002 --source dead@SPARK1 --prefix DIR [--ssh-key KEY]

The trainer box cannot ssh to the vLLM box, but the vLLM box can ssh to the trainer box. So the
trainer asks (`POST /pull {"dir": PATH}`, reached through an ssh -R tunnel) and this agent rsyncs
PATH from the trainer to the same absolute path here, then answers. Only paths under --prefix.
"""
import argparse
import http.server
import json
import os
import subprocess
import sys
import time
import urllib.request


def request_pull(url, path, timeout=300):
    """Ask the vLLM box to mirror `path`; returns the agent's answer ({"rsync_s": ...})."""
    body = json.dumps({"dir": path}).encode()
    req = urllib.request.Request(url, body, {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.load(resp)


def serve(a):
    prefix = os.path.realpath(a.prefix).rstrip("/") + "/"
    ssh = ["ssh", "-o", "BatchMode=yes"] + (["-i", a.ssh_key] if a.ssh_key else [])

    class Handler(http.server.BaseHTTPRequestHandler):
        def reply(self, code, obj):
            raw = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            if self.path == "/health":
                return self.reply(200, {"ok": True})
            self.reply(404, {"error": "no"})

        def do_POST(self):
            if self.path != "/pull":
                return self.reply(404, {"error": "no"})
            try:
                d = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)))["dir"]
            except (ValueError, KeyError, TypeError):
                return self.reply(400, {"error": "want {\"dir\": PATH}"})
            d = os.path.normpath(d)
            if not (d + "/").startswith(prefix) or ".." in d.split("/"):
                return self.reply(403, {"error": f"{d} is outside {prefix}"})
            t0 = time.monotonic()
            os.makedirs(d, exist_ok=True)
            r = subprocess.run(["rsync", "-a", "--delete", "-e", " ".join(ssh), f"{a.source}:{d}/", f"{d}/"],
                               capture_output=True, text=True)
            took = round(time.monotonic() - t0, 3)
            print(json.dumps({"ts": time.time(), "dir": d, "rc": r.returncode, "rsync_s": took}), flush=True)
            if r.returncode != 0:
                return self.reply(502, {"error": r.stderr[-400:], "rsync_s": took})
            self.reply(200, {"dir": d, "rsync_s": took})

        def log_message(self, *args):
            pass

    host, port = a.listen.rsplit(":", 1)
    print(f"lora_sync {a.listen} <- {a.source}, under {prefix}", file=sys.stderr, flush=True)
    http.server.ThreadingHTTPServer((host, int(port)), Handler).serve_forever()


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("serve")
    s.add_argument("--listen", default="127.0.0.1:8002")
    s.add_argument("--source", required=True, help="user@host of the trainer box")
    s.add_argument("--prefix", required=True, help="only directories under this are mirrored")
    s.add_argument("--ssh-key")
    a = ap.parse_args(argv)
    serve(a)


if __name__ == "__main__":
    main()
