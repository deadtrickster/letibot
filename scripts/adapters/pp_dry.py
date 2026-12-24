#!/usr/bin/env python3
"""Spark dry check of the layer split on real weights: stage 0's side.

    stage 1 (spark2): pp_stage.py --model SERVE --split 12 --master 10.77.0.1:29500
    stage 0 (spark1): pp_dry.py --model SERVE --split 12 --master 10.77.0.1:29500 --tokens 8192 --steps 3

Loads stage 0 (embeddings, n-gram table, layers [0, split), head) with LoRA, then runs forward and
backward on random token rows and an optimizer step on both stages. Prints one JSON line per step:
seconds, link seconds, host memory used. Appends gate items when --gate names gate.jsonl.
"""
import argparse
import json
import os
import subprocess
import sys
import time

import torch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pp_stage
from trl_letibot import load_model


def host_used_mib():
    with open("/proc/meminfo") as f:
        info = dict(line.split(":", 1) for line in f)
    kb = lambda k: int(info[k].split()[0])
    return (kb("MemTotal") - kb("MemAvailable")) // 1024


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--model", required=True)
    ap.add_argument("--split", type=int, default=12)
    ap.add_argument("--master", default="10.77.0.1:29500")
    ap.add_argument("--tokens", type=int, default=8192)
    ap.add_argument("--steps", type=int, default=3)
    ap.add_argument("--work", default=os.path.expanduser("~/runs/qwen4-pilot"))
    ap.add_argument("--gate")
    a = ap.parse_args(argv)
    from peft import get_peft_model

    dev = "cuda" if torch.cuda.is_available() else "cpu"
    copy = pp_stage.stage0_copy(a.model, os.path.join(a.work, f"serve-stage0-{a.split}"), a.split)
    t0 = time.monotonic()
    model = load_model(copy, False, 0, ngram_on_cpu=False) if dev == "cuda" else load_model(copy, False, "cpu", False)
    link = pp_stage.Link(a.master, 0, dev)
    remote = pp_stage.attach(model, link)
    model = get_peft_model(model, pp_stage.lora_config())
    model.gradient_checkpointing_enable(gradient_checkpointing_kwargs={"use_reentrant": False})
    model.enable_input_require_grads()
    opt = torch.optim.AdamW([p for p in model.parameters() if p.requires_grad], lr=2e-5)
    load_s = time.monotonic() - t0
    print(json.dumps({"loaded_s": round(load_s, 1), "host_used_mib": host_used_mib()}), flush=True)
    vocab = model.config.get_text_config().vocab_size
    peak = host_used_mib()
    rows = []
    for step in range(a.steps):
        ids = torch.randint(10, vocab - 10, (1, a.tokens), device=dev)
        t = time.monotonic()
        logits = model(input_ids=ids).logits
        loss = torch.nn.functional.cross_entropy(logits[0, :-1].float(), ids[0, 1:])
        loss.backward()
        opt.step()
        opt.zero_grad(set_to_none=True)
        pp_stage.remote_step(link, 2e-5, 1.0)
        if dev == "cuda":
            torch.cuda.synchronize()
        used = host_used_mib()
        peak = max(peak, used)
        row = {"step": step, "s": round(time.monotonic() - t, 2), "loss": round(loss.item(), 4),
               "host_used_mib": used, "remote_mb": remote._mb}
        rows.append(row)
        print(json.dumps(row), flush=True)
        del logits, loss
    adapter = os.path.join(a.work, "dry-adapter")
    model.save_pretrained(adapter)
    n = pp_stage.merge_remote_lora(link, adapter)
    link.send_obj({"op": "stop"})
    out = {"peak_host_used_mib": peak, "step_s": [r["s"] for r in rows], "adapter": adapter,
           "stage1_lora_tensors": n, "adapter_mb": round(os.path.getsize(os.path.join(adapter,
                                                                                      "adapter_model.safetensors")) / 2**20, 1)}
    print(json.dumps(out), flush=True)
    if a.gate:
        gate = os.path.join(os.path.dirname(os.path.abspath(__file__)), "gate.py")
        g = lambda *x: subprocess.run([sys.executable, "-I", gate, a.gate, *x], check=False)
        g("pp_vram_stage0", "green" if peak < 112640 else "red", "--value", str(peak))
        g("pp_step", "green", "--value", str(rows[-1]["s"]), "--note", f"s per {a.tokens}-token row, fwd+bwd+step")
        g("pp_adapter", "green" if n > 0 else "red", "--value", str(out["adapter_mb"]), "--note", "MB, both stages")
    return 0


if __name__ == "__main__":
    sys.exit(main())
