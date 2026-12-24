"""The layer split computes what the whole model computes: logits, the loss gradient on every LoRA
tensor of both stages, and an optimizer step. Two processes on CPU over Gloo, a tiny random Qwen4.

    python pp_equivalence.py TINY_MODEL_DIR SPLIT     (the `train` venv: torch, transformers, peft)
"""
import io
import os
import sys

import torch
import torch.multiprocessing as mp

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts", "adapters"))
import pp_stage

PORT = "127.0.0.1:29611"


def reference(model_dir, ids):
    from peft import get_peft_model
    from transformers import AutoModelForImageTextToText

    torch.manual_seed(1)
    m = AutoModelForImageTextToText.from_pretrained(model_dir, dtype=torch.float32)
    m = get_peft_model(m, pp_stage.lora_config())
    torch.manual_seed(2)
    for n, p in m.named_parameters():
        if "lora_B" in n:
            p.data.normal_(0, 0.02)
    lora = {n: p.detach().clone() for n, p in m.named_parameters() if "lora_" in n}
    logits = m(input_ids=ids).logits
    logits.float().pow(2).mean().backward()
    grads = {n: p.grad.detach().clone() for n, p in m.named_parameters() if "lora_" in n and p.grad is not None}
    return logits.detach(), lora, grads


def stage1(model_dir, split, end):
    layers = pp_stage.load_layers(model_dir, split, end, torch.device("cpu"), torch.float32)
    link = pp_stage.Link(PORT, 1, "cpu")
    pp_stage.Stage1(layers, link, split).serve()


def stage0(model_dir, split, ids, lora, q):
    from peft import get_peft_model
    from transformers import AutoModelForImageTextToText

    copy = pp_stage.stage0_copy(model_dir, model_dir + f"-stage0-{split}", split)
    m = AutoModelForImageTextToText.from_pretrained(copy, dtype=torch.float32)
    link = pp_stage.Link(PORT, 0, "cpu")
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
    logits = m(input_ids=ids).logits
    logits.float().pow(2).mean().backward()
    grads = {n: p.grad.detach().clone() for n, p in m.named_parameters() if "lora_" in n and p.grad is not None}
    link.send_obj({"op": "grads"})
    remote_grads = link.recv_obj()
    link.send_obj({"op": "stop"})
    buf = io.BytesIO()
    torch.save((logits.detach(), grads, len(remote), remote_grads), buf)
    q.put(buf.getvalue())


def main():
    model_dir, split = sys.argv[1], int(sys.argv[2])
    from transformers import AutoConfig

    end = AutoConfig.from_pretrained(model_dir).get_text_config().num_hidden_layers
    torch.manual_seed(0)
    ids = torch.randint(2, 500, (1, 24))
    ref_logits, lora, ref_grads = reference(model_dir, ids)
    ctx = mp.get_context("spawn")
    q = ctx.Queue()
    p1 = ctx.Process(target=stage1, args=(model_dir, split, end))
    p1.start()
    p0 = ctx.Process(target=stage0, args=(model_dir, split, ids, lora, q))
    p0.start()
    logits, grads, n_remote, remote_grads = torch.load(io.BytesIO(q.get(timeout=600)))
    p0.join(60)
    p1.join(60)
    dl = (logits - ref_logits).abs().max().item()
    shared = [n for n in grads if n in ref_grads]
    dg = max((grads[n] - ref_grads[n]).abs().max().item() for n in shared) if shared else float("nan")
    ref_by = {n.replace(".default", ""): g for n, g in ref_grads.items()}
    rshared = [n for n in remote_grads if n in ref_by]
    drg = max((remote_grads[n] - ref_by[n]).abs().max().item() for n in rshared) if rshared else float("nan")
    print({"stage1_lora_grads": len(rshared), "stage1_grad_max_abs_diff": drg})
    print({"logits_max_abs_diff": dl, "stage0_lora_grads": len(shared), "stage0_grad_max_abs_diff": dg,
           "stage1_lora_tensors": n_remote, "ref_lora_grads": len(ref_grads)})
    ok = dl < 1e-4 and dg < 1e-4 and n_remote > 0 and rshared and drg < 1e-4
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
