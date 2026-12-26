#!/usr/bin/env python3
"""Tool-use LoRA SFT on the qwen4 layer split (plan §18): stage 0 + this trainer on spark1, stage 1
(`pp_stage.py`) on spark2, exactly the 12-26 split. Adapter only.

    sft_tooluse.py --model SERVE_COPY --train T.jsonl --heldout H.jsonl --schemas S.json \
        --output-dir OUT --pipeline-split 12 --pipeline-master 10.77.0.1:29500 \
        [--epochs 2] [--save-steps 50] [--deadline 2026-12-28T05:50:00+01:00] [--max-steps N] \
        [--resume-from-checkpoint OUT/checkpoint-N] [--tf-eval before,after]

Every save is a PEFT adapter folder (`checkpoint-N/adapter_model.safetensors`) holding both stages'
LoRA, plus the small state a resume needs. The run saves and stops at `--deadline`, or after the
current step on SIGINT/SIGTERM, whatever the step. A resume loads stage 0 from the checkpoint and
sends stage 1 its layers; stage 1's AdamW moments start again from zero.

`--tf-eval` scores the held-out rows teacher-forced (one forward each): mean target NLL, token
accuracy and the share of rows whose every learned token is the greedy choice. `before` runs at step
0, where LoRA B is zero, so it is the base model; `after` runs on the final adapter.
`--eval-adapter DIR` runs only that eval on a saved adapter, for a pass the window had no time for.
"""
import argparse
import datetime as dt
import json
import os
import signal
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.dirname(HERE))
import sft_data  # noqa: E402

LORA_TARGETS = ["q_proj", "k_proj", "v_proj", "o_proj"]


def append_jsonl(path, obj):
    with open(path, "a") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")


def parser():
    p = argparse.ArgumentParser(description="tool-use LoRA SFT on the qwen4 layer split")
    p.add_argument("--model", required=True)
    p.add_argument("--train", required=True)
    p.add_argument("--heldout", required=True)
    p.add_argument("--schemas", required=True)
    p.add_argument("--output-dir", required=True)
    p.add_argument("--pipeline-split", type=int, default=12)
    p.add_argument("--pipeline-master", default="10.77.0.1:29500")
    p.add_argument("--gpu", type=int, default=0)
    p.add_argument("--cuda-fraction", type=float, default=0.0, help="PyTorch's cap on CUDA memory for stage 0")
    p.add_argument("--max-len", type=int, default=2048)
    p.add_argument("--epochs", type=float, default=2.0)
    p.add_argument("--max-steps", type=int, default=-1)
    p.add_argument("--grad-accum", type=int, default=16)
    p.add_argument("--learning-rate", type=float, default=1e-4)
    p.add_argument("--warmup-steps", type=int, default=10)
    p.add_argument("--lora-r", type=int, default=32)
    p.add_argument("--lora-alpha", type=int, default=64)
    p.add_argument("--save-steps", type=int, default=50)
    p.add_argument("--deadline", help="ISO time: save and stop at the first step end after it")
    p.add_argument("--resume-from-checkpoint")
    p.add_argument("--tf-eval", default="before,after", help="before, after, both comma-separated, or none")
    p.add_argument("--tf-eval-limit", type=int, default=0, help="score only the first N held-out rows")
    p.add_argument("--eval-adapter", help="no training: load this adapter folder, run the teacher-forced eval, exit")
    p.add_argument("--seed", type=int, default=0)
    return p


def ce_sum(model, input_ids, labels, chunk=512):
    """Sum of target-token NLL, token count, greedy hits and whether every learned token is greedy.
    Logits only for the positions from the first label on, in chunks, so the full-vocab upcast stays small."""
    import torch

    lab = labels[0]
    idx = (lab != sft_data.IGNORE).nonzero()
    first = int(idx[0])
    keep = input_ids.shape[1] - first + 1
    out = model(input_ids=input_ids, logits_to_keep=keep, use_cache=False, output_router_logits=False)
    logits = out.logits[0, :-1]  # position p predicts p + 1
    tgt = lab[first:]
    total = torch.zeros((), device=logits.device, dtype=torch.float32)
    hits = n = 0
    for s in range(0, tgt.shape[0], chunk):
        lg = logits[s:s + chunk].float()
        t = tgt[s:s + chunk]
        m = t != sft_data.IGNORE
        if m.any():
            total = total + torch.nn.functional.cross_entropy(lg[m], t[m], reduction="sum")
            hits += int((lg[m].argmax(-1) == t[m]).sum())
            n += int(m.sum())
    return total, n, hits


def tf_eval(model, examples, device, label, log):
    import torch

    model.eval()
    by = {}
    nll = toks = hits = exact = 0.0
    t0 = time.monotonic()
    with torch.no_grad():
        for e in examples:
            ids = torch.tensor([e["input_ids"]], device=device)
            lab = torch.tensor([e["labels"]], device=device)
            s, n, h = ce_sum(model, ids, lab)
            ok = h == n
            nll += float(s)
            toks += n
            hits += h
            exact += ok
            for key in ("kind", "tool"):
                b = by.setdefault(key, {}).setdefault(e[key], {"rows": 0, "exact": 0, "nll": 0.0, "tokens": 0})
                b["rows"] += 1
                b["exact"] += ok
                b["nll"] += float(s)
                b["tokens"] += n
    for g in by.values():
        for b in g.values():
            b["mean_nll"] = round(b.pop("nll") / max(1, b["tokens"]), 4)
            b["exact_rate"] = round(b["exact"] / b["rows"], 4)
    res = {"ts": time.time(), "event": "tf_eval", "label": label, "rows": len(examples),
           "mean_nll": round(nll / max(1, toks), 4), "token_acc": round(hits / max(1, toks), 4),
           "exact_rate": round(exact / max(1, len(examples)), 4), "secs": round(time.monotonic() - t0, 1), "by": by}
    append_jsonl(log, res)
    print(f"tf_eval {label}: rows {len(examples)} nll {res['mean_nll']} token_acc {res['token_acc']} "
          f"exact {res['exact_rate']} ({res['secs']} s)", file=sys.stderr, flush=True)
    model.train()
    return res


def stage1_state_from(ckpt, split):
    """Stage 1's LoRA tensors (layers >= split) from a saved adapter, in the names Stage1.load_lora_state reads."""
    from safetensors.torch import load_file

    import pp_stage

    state = load_file(os.path.join(ckpt, "adapter_model.safetensors"))
    return {k: v for k, v in state.items()
            if f"{pp_stage.LAYERS}." in k and int(k.split(f"{pp_stage.LAYERS}.", 1)[1].split(".", 1)[0]) >= split}


def main(argv=None):
    a = parser().parse_args(argv)
    import torch
    from peft import LoraConfig, get_peft_model
    from transformers import AutoTokenizer, Trainer, TrainerCallback, TrainingArguments

    import pp_stage

    os.makedirs(a.output_dir, exist_ok=True)
    log = os.path.join(a.output_dir, "train.jsonl")
    tok = AutoTokenizer.from_pretrained(a.model)
    schemas = json.load(open(a.schemas))["tools"]
    train, dropped = sft_data.load(a.train, tok, schemas, a.max_len)
    held, held_dropped = sft_data.load(a.heldout, tok, schemas, a.max_len)
    if a.tf_eval_limit:
        held = held[: a.tf_eval_limit]
    per_step = a.grad_accum
    steps_total = a.max_steps if a.max_steps > 0 else int(a.epochs * len(train) // per_step)
    append_jsonl(log, {"ts": time.time(), "event": "data", "train_rows": len(train), "train_dropped": len(dropped),
                       "heldout_rows": len(held), "heldout_dropped": len(held_dropped),
                       "train_tokens": sum(e["n_tokens"] for e in train),
                       "learned_tokens": sum(sum(1 for x in e["labels"] if x != sft_data.IGNORE) for e in train),
                       "rows_per_step": per_step, "steps_total": steps_total, "epochs": a.epochs,
                       "max_len": a.max_len, "deadline": a.deadline, "resume": a.resume_from_checkpoint})

    device = f"cuda:{a.gpu}" if torch.cuda.is_available() else "cpu"
    if a.cuda_fraction and device.startswith("cuda"):
        torch.cuda.set_per_process_memory_fraction(a.cuda_fraction, torch.device(device))
    t0 = time.monotonic()
    copy = pp_stage.stage0_copy(a.model, os.path.join(a.output_dir, f"serve-stage0-{a.pipeline_split}"),
                                a.pipeline_split)
    model = pp_stage.load_stage0(copy, device)
    link = pp_stage.Link(a.pipeline_master, 0, "cuda" if device.startswith("cuda") else "cpu")
    pp_stage.attach(model, link)
    model.config.use_cache = False
    append_jsonl(log, {"ts": time.time(), "event": "loaded", "secs": round(time.monotonic() - t0, 1)})
    model.gradient_checkpointing_enable(gradient_checkpointing_kwargs={"use_reentrant": False})
    model.enable_input_require_grads()
    model = get_peft_model(model, LoraConfig(r=a.lora_r, lora_alpha=a.lora_alpha, lora_dropout=0.0,
                                             target_modules=LORA_TARGETS, task_type="CAUSAL_LM"))
    n_lora = sum(p.numel() for p in model.parameters() if p.requires_grad)
    append_jsonl(log, {"ts": time.time(), "event": "lora", "stage0_trainable": n_lora})

    if a.eval_adapter:
        from peft import set_peft_model_state_dict
        from safetensors.torch import load_file

        set_peft_model_state_dict(model, load_file(os.path.join(a.eval_adapter, "adapter_model.safetensors")))
        link.send_obj({"op": "load", "state": stage1_state_from(a.eval_adapter, a.pipeline_split)})
        tf_eval(model, held, device, "adapter:" + os.path.basename(a.eval_adapter.rstrip("/")), log)
        link.send_obj({"op": "stop"})
        return 0

    if a.resume_from_checkpoint:
        st = stage1_state_from(a.resume_from_checkpoint, a.pipeline_split)
        if not st:
            sys.exit(f"{a.resume_from_checkpoint}: no stage 1 tensors (layers >= {a.pipeline_split}) in the adapter")
        link.send_obj({"op": "load", "state": st})
        append_jsonl(log, {"ts": time.time(), "event": "resume", "from": a.resume_from_checkpoint,
                           "stage1_tensors": len(st)})

    evals = {x.strip() for x in a.tf_eval.split(",") if x.strip() and x.strip() != "none"}
    if "before" in evals and not a.resume_from_checkpoint:
        tf_eval(model, held, device, "base", log)

    stop = {"why": None}
    deadline = dt.datetime.fromisoformat(a.deadline).timestamp() if a.deadline else None

    def on_signal(signum, _frame):
        stop["why"] = signal.Signals(signum).name
        print(f"{stop['why']}: saving and stopping after this step", file=sys.stderr, flush=True)

    signal.signal(signal.SIGINT, on_signal)
    signal.signal(signal.SIGTERM, on_signal)

    class Window(TrainerCallback):
        """Stage 1 steps with stage 0; every save carries stage 1's LoRA; a deadline or signal saves and stops."""

        def __init__(self):
            self.t = None

        def on_step_begin(self, args, state, control, **kw):
            self.t = time.monotonic()

        def on_optimizer_step(self, args, state, control, **kw):
            pp_stage.remote_step(link, trainer.lr_scheduler.get_last_lr()[0], args.max_grad_norm)

        def on_step_end(self, args, state, control, **kw):
            now = time.time()
            append_jsonl(log, {"ts": now, "step": state.global_step, "step_s": round(time.monotonic() - self.t, 2),
                               "epoch": round(state.epoch or 0, 4), "steps_total": state.max_steps,
                               "gpu_gib": round(torch.cuda.max_memory_allocated() / 2**30, 2)
                               if torch.cuda.is_available() else None})
            why = stop["why"] or ("deadline" if deadline and now >= deadline else None)
            if why:
                append_jsonl(log, {"ts": now, "event": "stop", "why": why, "step": state.global_step})
                control.should_save = True
                control.should_training_stop = True

        def on_log(self, args, state, control, logs=None, **kw):
            append_jsonl(log, {"ts": time.time(), "step": state.global_step, **(logs or {})})

        def on_save(self, args, state, control, **kw):
            ckpt = os.path.join(args.output_dir, f"checkpoint-{state.global_step}")
            n = pp_stage.merge_remote_lora(link, ckpt)
            append_jsonl(log, {"ts": time.time(), "event": "checkpoint", "step": state.global_step, "dir": ckpt,
                               "stage1_tensors": n})

    def collate(batch):
        e = batch[0]
        return {"input_ids": torch.tensor([e["input_ids"]]), "labels": torch.tensor([e["labels"]])}

    class SFT(Trainer):
        def compute_loss(self, model, inputs, return_outputs=False, num_items_in_batch=None):
            s, n, _ = ce_sum(model, inputs["input_ids"], inputs["labels"])
            loss = s / max(1, n)
            return (loss, None) if return_outputs else loss

    targs = TrainingArguments(
        output_dir=a.output_dir, per_device_train_batch_size=1, gradient_accumulation_steps=a.grad_accum,
        num_train_epochs=a.epochs, max_steps=a.max_steps, learning_rate=a.learning_rate,
        lr_scheduler_type="cosine", warmup_steps=a.warmup_steps, weight_decay=0.0, max_grad_norm=1.0,
        optim="adamw_torch", bf16=device.startswith("cuda"), use_cpu=not device.startswith("cuda"), logging_steps=1, save_strategy="steps", save_steps=a.save_steps,
        save_total_limit=None, save_only_model=False, report_to="none", seed=a.seed, data_seed=a.seed,
        remove_unused_columns=False, dataloader_num_workers=0, gradient_checkpointing=False,
    )
    trainer = SFT(model=model, args=targs, train_dataset=train, data_collator=collate, processing_class=tok)
    # Our loss is a per-row mean: the Trainer must divide by the accumulation steps itself.
    trainer.model_accepts_loss_kwargs = False
    trainer.add_callback(Window())
    trainer.train(resume_from_checkpoint=a.resume_from_checkpoint)
    final = os.path.join(a.output_dir, "final")
    model.save_pretrained(final)
    n = pp_stage.merge_remote_lora(link, final)
    append_jsonl(log, {"ts": time.time(), "event": "final", "dir": final, "step": trainer.state.global_step,
                       "stage1_tensors": n, "stopped_by": stop["why"]})
    if "after" in evals and not stop["why"] and not (deadline and time.time() >= deadline):
        tf_eval(model, held, device, f"adapter-step{trainer.state.global_step}", log)
    link.send_obj({"op": "stop"})
    return 0


if __name__ == "__main__":
    sys.exit(main())
