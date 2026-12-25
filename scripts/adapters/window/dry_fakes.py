#!/usr/bin/env python3
"""CPU-only stand-ins for the window's processes, for `window-1226.sh dry-run`. No torch, no GPU.

    dry_fakes.py vllm --listen 127.0.0.1:PORT --log FILE    /health, /v1/models, /v1/load_lora_adapter
    dry_fakes.py stage --seconds N                          idles like stage 1 waiting on the link
    dry_fakes.py trainer --out DIR --vllm URL --pull URL --sync-log FILE --steps N [--ramp-mib M]

The fake trainer writes train.jsonl, an adapter folder per step, asks the vLLM box to pull it and
loads it, like trl_letibot.py's sync. With --ramp-mib it then grows host memory in touched steps,
so gb10-watchdog's floor rule has something to kill.
"""
import argparse
import http.server
import json
import os
import sys
import time
import urllib.request

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
import lora_sync


def jsonl(path, obj):
    with open(path, "a") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")


def vllm(a):
    loads = []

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
                return self.reply(200, {})
            if self.path == "/v1/models":
                return self.reply(200, {"data": [{"id": "qwen4-rollout"}] + [{"id": n} for n in loads]})
            self.reply(404, {})

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
            if self.path != "/v1/load_lora_adapter":
                return self.reply(404, {})
            path = body.get("lora_path", "")
            ok = os.path.isfile(os.path.join(path, "adapter_model.safetensors"))
            jsonl(a.log, {"ts": time.time(), "load": body.get("lora_name"), "path": path, "present_here": ok})
            if not ok:
                return self.reply(400, {"error": f"{path} is not on this box"})
            loads.append(body.get("lora_name"))
            self.reply(200, {"loaded": body.get("lora_name")})

        def log_message(self, *args):
            pass

    host, port = a.listen.rsplit(":", 1)
    http.server.ThreadingHTTPServer((host, int(port)), Handler).serve_forever()


def stage(a):
    print("stage 1 (fake): waiting on the link", flush=True)
    time.sleep(a.seconds)


def trainer(a):
    os.makedirs(a.out, exist_ok=True)
    lora = os.path.join(a.out, ".vllm_lora")
    for step in range(1, a.steps + 1):
        name = f"trl-policy-v{step}"
        d = os.path.join(lora, name)
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, "adapter_model.safetensors"), "wb") as f:
            f.write(os.urandom(1 << 20))
        t0 = time.monotonic()
        lora_sync.request_pull(a.pull, lora)
        t1 = time.monotonic()
        req = urllib.request.Request(a.vllm.rstrip("/") + "/v1/load_lora_adapter",
                                     json.dumps({"lora_name": name, "lora_path": d, "load_inplace": True}).encode(),
                                     {"Content-Type": "application/json"})
        urllib.request.urlopen(req, timeout=30).read()
        jsonl(a.sync_log, {"ts": time.time(), "adapter": name, "rsync_s": round(t1 - t0, 3),
                           "load_s": round(time.monotonic() - t1, 3)})
        jsonl(os.path.join(a.out, "train.jsonl"), {"ts": time.time(), "step": step, "loss": 0.0, "fake": True})
        print(f"step {step} synced {name}", flush=True)
    held = []
    for _ in range(a.ramp_mib // a.ramp_step_mib):
        b = bytearray(a.ramp_step_mib << 20)
        b[::4096] = b"\1" * len(b[::4096])
        held.append(b)
        print(f"ramp {len(held) * a.ramp_step_mib} MiB", flush=True)
        time.sleep(a.ramp_pause)
    if a.ramp_mib:
        print("ramp done and not killed", flush=True)
        return 3
    time.sleep(a.idle)
    return 0


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    v = sub.add_parser("vllm")
    v.add_argument("--listen", required=True)
    v.add_argument("--log", required=True)
    s = sub.add_parser("stage")
    s.add_argument("--seconds", type=float, default=600)
    t = sub.add_parser("trainer")
    t.add_argument("--out", required=True)
    t.add_argument("--vllm", required=True)
    t.add_argument("--pull", required=True)
    t.add_argument("--sync-log", required=True)
    t.add_argument("--steps", type=int, default=3)
    t.add_argument("--ramp-mib", type=int, default=0)
    t.add_argument("--ramp-step-mib", type=int, default=64)
    t.add_argument("--ramp-pause", type=float, default=0.2)
    t.add_argument("--idle", type=float, default=600)
    a = ap.parse_args(argv)
    return {"vllm": vllm, "stage": stage, "trainer": trainer}[a.cmd](a) or 0


if __name__ == "__main__":
    sys.exit(main())
