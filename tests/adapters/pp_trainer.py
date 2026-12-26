"""The layer split trains like the whole model: the MoE load-balancing loss covers both stages' routers,
gradient clipping uses one norm over both stages, and a resumed run takes the same steps as one that never
stopped. Two processes on CPU over Gloo, a tiny random Qwen4 MoE.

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


def fused_head(m):
    """TRL's fused LM head, added before PEFT as TRL does: its aux loss is Mixtral's function."""
    from trl.trainer.utils import add_fused_lm_head

    add_fused_lm_head(m)


def reference_model(model_dir, fused=False):
    from peft import get_peft_model
    from transformers import AutoModelForImageTextToText

    torch.manual_seed(1)
    m = AutoModelForImageTextToText.from_pretrained(model_dir, dtype=torch.float32, experts_implementation="eager")
    if fused:
        fused_head(m)
    m = get_peft_model(m, pp_stage.lora_config())
    lora_b_noise(m)
    return m


def split_model(model_dir, split, port, lora, fused=False):
    """Stage 0 with the reference's LoRA on both stages."""
    from peft import get_peft_model

    copy = pp_stage.stage0_copy(model_dir, model_dir + f"-stage0-{split}", split)
    m = pp_stage.load_stage0(copy, "cpu", dtype=torch.float32, experts="eager")
    link = pp_stage.Link(f"127.0.0.1:{port}", 0, "cpu")
    pp_stage.attach(m, link)
    if fused:
        fused_head(m)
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


# --- 1. load-balancing loss over both stages -----------------------------------------------------

def aux_forward(model, ids, fused):
    # The trainer's forward runs under bf16 autocast; the fused variant checks that path too.
    with torch.autocast("cpu", dtype=torch.bfloat16, enabled=fused):
        return _aux_forward(model, ids, fused)


def _aux_forward(model, ids, fused):
    if fused:
        out = model(input_ids=ids, shift_labels=ids.roll(-1, 1), fused_lm_head=True, output_router_logits=True)
    else:
        out = model(input_ids=ids, output_router_logits=True)
    return out.aux_loss


def aux_split(model_dir, split, port, lora, ids, fused):
    m, link = split_model(model_dir, split, port, lora, fused)
    aux = aux_forward(m, ids, fused)
    aux.backward()
    grads = lora_grads(m)
    link.send_obj({"op": "grads"})
    grads.update(link.recv_obj())
    link.send_obj({"op": "stop"})
    return aux.detach(), grads


def test_aux(model_dir, split, ids, port, fused):
    ref = reference_model(model_dir, fused)
    lora = {n: p.detach().clone() for n, p in ref.named_parameters() if "lora_" in n}
    aux_ref = aux_forward(ref, ids, fused)
    aux_ref.backward()
    ref_grads = lora_grads(ref)
    aux, grads = run_pair(model_dir, split, port, aux_split, lora, ids, fused)
    dg, n = max_diff(grads, ref_grads)
    da = abs(aux.item() - aux_ref.item())
    ok = da < TOL and dg < TOL and n == len(ref_grads)
    print({"test": "aux_loss" + ("_fused" if fused else ""), "aux_ref": aux_ref.item(), "aux_split": aux.item(),
           "aux_abs_diff": da, "lora_grads": n, "grad_max_abs_diff": dg, "ok": ok})
    return ok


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


# --- 3. checkpoint and resume through the HF Trainer ---------------------------------------------

def train_split(model_dir, split, port, lora, rows, out_dir, max_steps, resume):
    from datasets import Dataset
    from transformers import Trainer, TrainingArguments

    m, link = split_model(model_dir, split, port, lora)

    class T(Trainer):
        def compute_loss(self, model, inputs, return_outputs=False, num_items_in_batch=None):
            ids = inputs["input_ids"]
            out = model(input_ids=ids, labels=ids, output_router_logits=True)
            return out.loss

    args = TrainingArguments(output_dir=out_dir, per_device_train_batch_size=1, gradient_accumulation_steps=2,
                             max_steps=max_steps, learning_rate=5e-3, lr_scheduler_type="linear", warmup_steps=1,
                             max_grad_norm=0.5, save_strategy="steps", save_steps=1, logging_steps=1,
                             report_to="none", use_cpu=True, seed=7, data_seed=7, optim="adamw_torch",
                             dataloader_num_workers=0, save_only_model=False)
    ds = Dataset.from_dict({"input_ids": rows})
    trainer = T(model=m, args=args, train_dataset=ds)
    pp_stage.pipeline_hooks(trainer, link)
    trainer.train(resume_from_checkpoint=resume)
    norms = [r["grad_norm"] for r in trainer.state.log_history if "grad_norm" in r]
    return {"norms": norms}


def adapter(ckpt):
    from safetensors.torch import load_file

    return load_file(os.path.join(ckpt, "adapter_model.safetensors"))


def stage1_moments(ckpt):
    st = torch.load(os.path.join(ckpt, pp_stage.STAGE1_STATE), weights_only=False)["optimizer"]["state"]
    return {f"{i}.{k}": v for i, s in st.items() for k, v in s.items() if torch.is_tensor(v)}


def test_resume(model_dir, split, work, port):
    ref = reference_model(model_dir)
    lora = {n: p.detach().clone() for n, p in ref.named_parameters() if "lora_" in n}
    del ref
    g = torch.Generator().manual_seed(3)
    rows = torch.randint(2, 500, (16, 20), generator=g).tolist()
    a, b, c = (os.path.join(work, x) for x in ("straight", "resumed", "control"))
    for d in (a, b, c):
        shutil.rmtree(d, ignore_errors=True)
    full = run_pair(model_dir, split, port, train_split, lora, rows, a, 4, None)
    # Resume from step 2 in fresh processes: a new stage 1 knows nothing but the checkpoint.
    os.makedirs(b)
    shutil.copytree(os.path.join(a, "checkpoint-2"), os.path.join(b, "checkpoint-2"))
    resumed = run_pair(model_dir, split, port + 1, train_split, lora, rows, b, 4, os.path.join(b, "checkpoint-2"))
    # Control: the same resume without stage 1's optimizer state must not match.
    os.makedirs(c)
    shutil.copytree(os.path.join(a, "checkpoint-2"), os.path.join(c, "checkpoint-2"))
    os.remove(os.path.join(c, "checkpoint-2", pp_stage.STAGE1_STATE))
    run_pair(model_dir, split, port + 2, train_split, lora, rows, c, 4, os.path.join(c, "checkpoint-2"))
    ok = True
    for step in (3, 4):
        ka, kb, kc = (os.path.join(d, f"checkpoint-{step}") for d in (a, b, c))
        wa, wb, wc = adapter(ka), adapter(kb), adapter(kc)
        stage1_keys = [k for k in wa if int(k.split("layers.", 1)[1].split(".", 1)[0]) >= split]
        dw, n = max_diff(wb, wa)
        dm, nm = max_diff(stage1_moments(kb), stage1_moments(ka))
        dc, _ = max_diff(wc, wa)
        step_ok = dw == 0.0 and dm == 0.0 and n == len(wa) and stage1_keys and nm > 0 and dc > 0
        ok = ok and step_ok
        print({"test": f"resume_step_{step}", "lora_tensors": n, "stage1_lora_tensors": len(stage1_keys),
               "lora_max_abs_diff": dw, "stage1_adam_tensors": nm, "stage1_adam_max_abs_diff": dm,
               "control_without_stage1_state_diff": dc, "ok": bool(step_ok)})
    # Steps after the resume log the same global norm.
    same_norms = full["norms"][2:] == resumed["norms"][-2:]
    print({"test": "resume_grad_norms", "straight": full["norms"], "resumed": resumed["norms"], "ok": same_norms})
    return ok and same_norms


def main():
    model_dir, split, work = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    os.makedirs(work, exist_ok=True)
    torch.manual_seed(0)
    ids = torch.randint(2, 500, (1, 24))
    results = [test_aux(model_dir, split, ids, 29621, False), test_aux(model_dir, split, ids, 29622, True),
               test_clip(model_dir, split, ids, 29623), test_resume(model_dir, split, work, 29624)]
    print("PASS" if all(results) else "FAIL")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
