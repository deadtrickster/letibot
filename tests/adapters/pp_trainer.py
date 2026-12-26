"""The layer split trains like the whole model: gradient clipping uses one norm over both stages. Two processes on CPU over Gloo, a tiny random Qwen4 MoE.

    python pp_trainer.py TINY_MODEL_DIR SPLIT WORK_DIR     (the `train` venv: torch, transformers, peft)
"""
import io
import os
import shutil
import sys

import torch
import torch.multiprocessing as mp

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts", "adapters"))
import pp_stage

TOL = 1e-6


def stage1(model_dir, split, end, port):
    layers = pp_stage.load_layers(model_dir, split, end, torch.device("cpu"), torch.float32, experts="eager")
    link = pp_stage.Link(f"127.0.0.1:{port}", 1, "cpu")
    pp_stage.Stage1(layers, link, split).serve()


def lora_b_noise(model):
    """lora_B starts at zero; give it values so every LoRA tensor has a gradient."""
    g = torch.Generator().manual_seed(2)
    for n, p in sorted(model.named_parameters()):
        if "lora_B" in n:
            p.data.copy_(torch.randn(p.shape, generator=g) * 0.02)


def reference_model(model_dir):
    from peft import get_peft_model
    from transformers import AutoModelForImageTextToText

    torch.manual_seed(1)
    m = AutoModelForImageTextToText.from_pretrained(model_dir, dtype=torch.float32, experts_implementation="eager")
    m = get_peft_model(m, pp_stage.lora_config())
    lora_b_noise(m)
    return m


def split_model(model_dir, split, port, lora):
    """Stage 0 with the reference's LoRA on both stages."""
    from peft import get_peft_model

    copy = pp_stage.stage0_copy(model_dir, model_dir + f"-stage0-{split}", split)
    m = pp_stage.load_stage0(copy, "cpu", dtype=torch.float32, experts="eager")
    link = pp_stage.Link(f"127.0.0.1:{port}", 0, "cpu")
    pp_stage.attach(m, link)
    m = get_peft_model(m, pp_stage.lora_config())
    own = dict(m.named_parameters())
    remote = {}
    for n, v in lora.items():
        if n in own:
            own[n].data.copy_(v)
        else:
            remote[n.replace(".default", "")] = v
    link.send_obj({"op": "load", "state": remote})
    return m, link


def lora_grads(model):
    return {n.replace(".default", ""): p.grad.detach().clone()
            for n, p in model.named_parameters() if "lora_" in n and p.grad is not None}


def run_pair(model_dir, split, port, fn, *args):
    from transformers import AutoConfig

    end = AutoConfig.from_pretrained(model_dir).get_text_config().num_hidden_layers
    ctx = mp.get_context("spawn")
    q = ctx.Queue()
    p1 = ctx.Process(target=stage1, args=(model_dir, split, end, port))
    p1.start()
    p0 = ctx.Process(target=_stage0_main, args=(fn, model_dir, split, port, q, *args))
    p0.start()
    out = torch.load(io.BytesIO(q.get(timeout=900)), weights_only=False)
    p0.join(60)
    p1.join(60)
    if p0.exitcode or p1.exitcode:
        raise SystemExit(f"stage 0 exit {p0.exitcode}, stage 1 exit {p1.exitcode}")
    return out


def _stage0_main(fn, model_dir, split, port, q, *args):
    buf = io.BytesIO()
    torch.save(fn(model_dir, split, port, *args), buf)
    q.put(buf.getvalue())


def max_diff(a, b):
    keys = sorted(set(a) & set(b))
    if not keys or set(a) != set(b):
        return float("inf"), len(keys)
    return max((a[k] - b[k]).abs().max().item() for k in keys), len(keys)


# --- 2. one gradient norm over both stages -------------------------------------------------------

def clip_split(model_dir, split, port, lora, ids, max_norm):
    m, link = split_model(model_dir, split, port, lora)
    m(input_ids=ids).logits.float().pow(2).mean().backward()
    total = pp_stage.clip_grad_norm_global([p for p in m.parameters() if p.requires_grad], link, max_norm)
    grads = lora_grads(m)
    link.send_obj({"op": "grads"})
    grads.update(link.recv_obj())
    link.send_obj({"op": "stop"})
    return total, grads


def test_clip(model_dir, split, ids, port):
    ref = reference_model(model_dir)
    lora = {n: p.detach().clone() for n, p in ref.named_parameters() if "lora_" in n}
    ref(input_ids=ids).logits.float().pow(2).mean().backward()
    grads = lora_grads(ref)
    layer = lambda n: int(n.split("layers.", 1)[1].split(".", 1)[0])
    norm = lambda gs: torch.linalg.vector_norm(torch.stack([torch.linalg.vector_norm(g) for g in gs])).item()
    n0 = norm([g for n, g in grads.items() if layer(n) < split])
    n1 = norm([g for n, g in grads.items() if layer(n) >= split])
    total = norm(list(grads.values()))
    max_norm = (max(n0, n1) + total) / 2
    # The case per-stage clipping misses: each stage under max_norm, the two together over it.
    assert max(n0, n1) < max_norm < total, (n0, n1, total)
    torch.nn.utils.clip_grad_norm_([p for p in ref.parameters() if p.grad is not None], max_norm)
    ref_grads = lora_grads(ref)
    got_total, got = run_pair(model_dir, split, port, clip_split, lora, ids, max_norm)
    dg, n = max_diff(got, ref_grads)
    dn = abs(got_total.item() - total)
    ok = dg < TOL and dn < TOL and n == len(ref_grads)
    print({"test": "global_clip", "stage0_norm": n0, "stage1_norm": n1, "global_norm": total, "max_norm": max_norm,
           "split_global_norm": got_total.item(), "clipped_grad_max_abs_diff": dg, "lora_grads": n, "ok": ok})
    return ok


def main():
    model_dir, split, work = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    os.makedirs(work, exist_ok=True)
    torch.manual_seed(0)
    ids = torch.randint(2, 500, (1, 24))
    results = [test_clip(model_dir, split, ids, 29623)]
    print("PASS" if all(results) else "FAIL")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
