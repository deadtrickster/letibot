"""TRL glue: AsyncGRPO with letibot rollouts (plan §6.2 item 5, route A).

`LetibotAsyncGRPOTrainer` is `AsyncGRPOTrainer` whose rollout loop runs a letibot one-shot per
generation (rollout.py) instead of TRL's own turn loop. The loop starts the recording proxy in the
rollout process, in front of the trainer's vLLM, and names the current adapter version on every
call. Each rollout's records become TRL `TurnRecord`s; TRL builds the rows and the GRPO groups.

Imported only where TRL is installed (the `train` venv); rollout.py, capture.py and proxy.py are not.
"""
import argparse
import asyncio
import json
import logging
import os
import sys
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import capture
import pp_stage
import chat_rollout
import letichat
import proxy
import rollout as rolloutlib
import tasks as tasklib
from transformers import TrainerCallback
from trl import AsyncGRPOTrainer
from trl.trainer.async_grpo_trainer import AsyncRolloutLoop, Rollout, TurnRecord

logger = logging.getLogger(__name__)

# The sampling TRL's logprobs assume: the whole vocabulary, no penalties (vLLM would fill a penalty
# from the model's generation config otherwise).
FULL_VOCAB = {"top_p": 1.0, "top_k": -1, "min_p": 0.0, "repetition_penalty": 1.0,
              "presence_penalty": 0.0, "frequency_penalty": 0.0}


def append_jsonl(path, obj):
    """One line per event, for the window's dashboard (its file source tails these)."""
    if not path:
        return
    with open(path, "a") as f:
        f.write(json.dumps(obj, separators=(",", ":")) + "\n")


class JsonlLog(TrainerCallback):
    """The trainer's per-step logs (loss, reward mean/std, step time, ...) as JSON lines."""

    def __init__(self, path):
        self.path = path

    def on_log(self, args, state, control, logs=None, **kwargs):
        append_jsonl(self.path, {"ts": time.time(), "step": state.global_step, **(logs or {})})

    def on_save(self, args, state, control, **kwargs):
        append_jsonl(self.path, {"ts": time.time(), "step": state.global_step, "event": "checkpoint",
                                 "dir": os.path.join(args.output_dir, f"checkpoint-{state.global_step}")})


_NO_CANDIDATES = []  # shared by every token without a candidate set; TRL only reads sampling masks


def compact_sampling_masks():
    """TRL keeps one empty candidate list per token in each queued sample, ~64 B a token. max_staleness 8
    queues ~19k samples in the rollout process; one shared empty list saves ~1.3 GB of spark1's headroom."""
    import trl.trainer.async_grpo_trainer as agt

    chain = agt._chain_to_sequences
    if getattr(chain, "compact", False):
        return

    def compact(rollout):
        sequences, drifts = chain(rollout)
        for seq in sequences:
            seq.sampling_mask = [m if m else _NO_CANDIDATES for m in seq.sampling_mask]
        return sequences, drifts

    compact.compact = True
    agt._chain_to_sequences = compact


class LetibotRolloutLoop(AsyncRolloutLoop):
    _EMPTY = Rollout([], [], [])

    def __init__(self, *, letibot, **loop_kwargs):
        super().__init__(**loop_kwargs)
        compact_sampling_masks()
        self.lb = letibot
        self.tasks = tasklib.by_prompt(tasklib.load_tasks(letibot["tasks_dir"], letibot.get("split")))
        self._start_proxy(letibot)

    def _start_proxy(self, letibot):
        """The recording proxy in this process, naming the current adapter version on every call."""
        sampling = dict(FULL_VOCAB, temperature=self.config.temperature)
        cfg = proxy.Config(
            letibot["vllm_url"], letibot["records"], "vllm", sampling,
            {"enable_thinking": bool(letibot.get("thinking", False))},
            model_fn=lambda: self._request_model,
        )
        self._proxy = proxy.serve(letibot.get("proxy_listen", "127.0.0.1:8300"), cfg)
        self._proxy_thread = threading.Thread(target=self._proxy.serve_forever, name="rollout-proxy", daemon=True)
        self._proxy_thread.start()
        host, port = self._proxy.server_address[:2]
        self._proxy_url = f"http://{host}:{port}"
        self._pool = ThreadPoolExecutor(max_workers=max(1, self.config.max_concurrent_rollouts),
                                        thread_name_prefix="letibot-rollout")

    def _args(self, task, rid, seed):
        a = rolloutlib.parser().parse_args([
            "--task", task["dir"], "--repo", self.lb["repo"], "--work", self.lb["work"],
            "--proxy", self._proxy_url, "--records", self.lb["records"],
            "--id", rid, "--seed", str(seed),
            "--where", self.lb.get("where", "firecode"), "--verify-in", self.lb.get("verify_in", "firecode"),
            "--budget", self.lb.get("budget", "30m"), "--max-rounds", str(self.lb.get("max_rounds", 50)),
            "--window", str(self.lb.get("window", 65536)),
            "--w-eff", str(self.lb.get("w_eff", capture.W_TOOL_EFFICIENCY)),
            "--tool-budget", str(self.lb.get("tool_budget", capture.TOOL_BUDGET)),
        ])
        for v in self.lb.get("vm_args", []):
            a.vm_arg.append(v)
        if self.lb.get("harnessd"):
            a.harnessd = self.lb["harnessd"]
        return a

    def _rollout_one(self, prompt, group_id):
        task = self.tasks.get(prompt[-1]["content"])
        if task is None:
            logger.warning("no task for this prompt; rollout unscorable")
            return self._EMPTY
        rid = uuid.uuid4().hex[:12]
        try:
            out = rolloutlib.run(self._args(task, rid, group_id))
        except Exception:
            logger.warning("letibot rollout %s failed; unscorable", rid, exc_info=True)
            return self._EMPTY
        append_jsonl(self.lb.get("rollouts_log"), out)
        if out.get("unscorable"):
            logger.warning("rollout %s (%s) unscorable: %s", rid, task["id"], out["unscorable"])
            return self._EMPTY
        records = capture.load_records(out["records"])
        turns = [TurnRecord(t["prompt_ids"], t["output_ids"], t["output_log_probs"], t["output_mask"])
                 for t in capture.turns(records)]
        return Rollout(
            capture.completion_messages(records),
            [i for t in turns for i in t.output_ids],
            turns,
            out.get("tool_calls") or 0,
            out.get("tool_errors") or 0,
            out.get("reward"),
            rid,
        )

    async def generate_one(self, prompt, tools, group_id=0):
        loop = asyncio.get_running_loop()
        return await loop.run_in_executor(self._pool, self._rollout_one, prompt, group_id)


def task_key(messages):
    return json.dumps(messages, ensure_ascii=False, sort_keys=True)


class LetichatRolloutLoop(LetibotRolloutLoop):
    """letichat tasks (plan §10): one request through the proxy, letichat.verify scores it."""

    def __init__(self, *, letibot, **loop_kwargs):
        AsyncRolloutLoop.__init__(self, **loop_kwargs)
        compact_sampling_masks()
        self.lb = letibot
        self.tasks = {task_key(t["messages"]): t for t in letichat_tasks(letibot.get("split"))}
        self._start_proxy(letibot)

    def _rollout_one(self, prompt, group_id):
        task = self.tasks.get(task_key(prompt))
        if task is None:
            logger.warning("no letichat task for this prompt; rollout unscorable")
            return self._EMPTY
        out = chat_rollout.run(task, self._proxy_url, self.lb["records"], rid=uuid.uuid4().hex[:12])
        append_jsonl(self.lb.get("rollouts_log"), out)
        if out.get("unscorable"):
            return self._EMPTY
        records = capture.load_records(out["records"])
        turns = [TurnRecord(t["prompt_ids"], t["output_ids"], t["output_log_probs"], t["output_mask"])
                 for t in capture.turns(records)]
        return Rollout(capture.completion_messages(records), [i for t in turns for i in t.output_ids], turns,
                       out.get("tool_calls") or 0, 0, out.get("reward"), out["rollout_id"])


def letichat_tasks(split):
    tasks = letichat.all_tasks()
    if split in ("train", "heldout"):
        tasks = letichat.split(tasks)[0 if split == "train" else 1]
    return tasks


class LetibotAsyncGRPOTrainer(AsyncGRPOTrainer):
    loop_cls = LetibotRolloutLoop

    def __init__(self, *args, letibot, **kwargs):
        self._rollout_loop_kwargs = {"letibot": letibot}
        if letibot.get("workload") == "letichat":
            self.loop_cls = LetichatRolloutLoop
        super().__init__(*args, **kwargs)


def build_parser():
    p = argparse.ArgumentParser(description="AsyncGRPO LoRA on letibot rollouts")
    p.add_argument("--model", required=True, help="the serve copy vLLM serves (prepare_model.py)")
    p.add_argument("--vllm-url", default="http://127.0.0.1:8000")
    p.add_argument("--workload", choices=("letichat", "letibot"), default="letichat")
    p.add_argument("--tasks-dir", help="letibot workload: the verifier task folders")
    p.add_argument("--split", default="train")
    p.add_argument("--repo", help="letibot workload: a clone holding the base commits")
    p.add_argument("--work", help="letibot workload: rollout workspaces")
    p.add_argument("--records", required=True)
    p.add_argument("--output-dir", required=True)
    p.add_argument("--where", default="firecode")
    p.add_argument("--vm-arg", action="append", default=[])
    p.add_argument("--harnessd")
    p.add_argument("--window", type=int, default=65536)
    p.add_argument("--max-completion-length", type=int, default=8192)
    p.add_argument("--lora-r", type=int, default=32)
    p.add_argument("--lora-alpha", type=int, default=64)
    p.add_argument("--lora-target-modules", default="q_proj,k_proj,v_proj,o_proj")
    p.add_argument("--load-in-4bit", action="store_true", help="variant A: QLoRA NF4 trainer")
    p.add_argument("--gpu", type=int, default=0, help="the trainer's device index under CUDA_VISIBLE_DEVICES")
    p.add_argument("--ngram-device", choices=("cpu", "gpu"), default="cpu",
                   help="the frozen 38 GiB n-gram table: cpu on a discrete GPU, gpu on unified memory")
    p.add_argument("--learning-rate", type=float, default=2e-5)
    p.add_argument("--num-generations", type=int, default=8)
    p.add_argument("--gradient-accumulation-steps", type=int, default=16)
    p.add_argument("--max-inflight", type=int, default=16)
    p.add_argument("--max-staleness", type=int, default=8)
    p.add_argument("--temperature", type=float, default=0.8)
    p.add_argument("--max-steps", type=int, default=150)
    p.add_argument("--save-steps", type=int, default=5)
    p.add_argument("--w-eff", type=float, default=capture.W_TOOL_EFFICIENCY)
    p.add_argument("--resume-from-checkpoint")
    p.add_argument("--vllm-sync-to", help="user@host of a vLLM on another box: adapters are mirrored there")
    p.add_argument("--vllm-sync-pull", help="URL of that box's lora_sync.py: it pulls each adapter from here")
    p.add_argument("--sync-log", help="sync.jsonl path (default: beside the adapter folder)")
    p.add_argument("--keep-ids", help="solve-rate summary.json: train only on its kept_ids (mixed groups)")
    p.add_argument("--ngram-buffer", action="store_true", help="keep the n-gram table whole per rank (FSDP)")
    p.add_argument("--pipeline-split", type=int, help="layers [split, N) run on stage 1 (pp_stage.py)")
    p.add_argument("--pipeline-master", default="10.77.0.1:29500", help="this box's HOST:PORT on the stage link")
    return p


NGRAM = "model.language_model.layers.1.ple.ple_embedding.ngram_embedding"


def ngram_as_buffers(model):
    """The frozen n-gram tables as buffers, not Parameters: FSDP shards Parameters and would all-gather the
    whole 38 GiB table for every lookup; a buffer stays whole on each rank and is never trained or sharded."""
    import torch

    moved = 0
    for name, module in model.named_modules():
        if ".ngram_embedding" in name and isinstance(module, torch.nn.Embedding):
            w = module.weight.data
            del module.weight
            module.register_buffer("weight", w, persistent=False)
            moved += w.numel() * w.element_size()
    return moved


def sync_adapters_to(trainer, target, lora_dir, pull_url=None, log=None):
    """vLLM on another box reads the adapter path TRL posts: mirror the adapter folder there first (same
    absolute path, tens of MB), then let TRL load it. `target` pushes over ssh; `pull_url` asks the
    vLLM box's lora_sync.py to pull, for a trainer box that cannot ssh there. Main process only."""
    import subprocess

    import lora_sync

    client = trainer.vllm_client
    load = client.load_lora_adapter
    log = log or os.path.join(os.path.dirname(lora_dir), "sync.jsonl")

    def load_remote(name, path):
        t0 = time.monotonic()
        if pull_url:
            lora_sync.request_pull(pull_url, lora_dir.rstrip("/"))
        else:
            subprocess.run(["ssh", "-o", "BatchMode=yes", target, "mkdir", "-p", lora_dir], check=True)
            subprocess.run(["rsync", "-a", "--delete", "-e", "ssh -o BatchMode=yes", lora_dir.rstrip("/") + "/",
                            f"{target}:{lora_dir.rstrip('/')}/"], check=True)
        t1 = time.monotonic()
        out = load(name, path)
        append_jsonl(log, {"ts": time.time(), "adapter": name, "rsync_s": round(t1 - t0, 3),
                           "load_s": round(time.monotonic() - t1, 3)})
        return out

    client.load_lora_adapter = load_remote


def load_model(path, four_bit, gpu=0, ngram_on_cpu=True, experts="grouped_mm"):
    """The trainer's model, with the frozen 38 GiB n-gram table in host memory from the start: loaded
    whole on one 96 GB GPU it does not fit, and vLLM keeps it on the host too. Variant A quantizes
    the rest to NF4 (QLoRA); variant B keeps bf16."""
    import torch
    from transformers import AutoConfig, AutoModelForCausalLM, AutoModelForImageTextToText, BitsAndBytesConfig

    cfg = AutoConfig.from_pretrained(path)
    loader = AutoModelForImageTextToText if cfg.get_text_config() is not cfg else AutoModelForCausalLM
    kw = {}
    if four_bit:
        kw["quantization_config"] = BitsAndBytesConfig(
            load_in_4bit=True, bnb_4bit_quant_type="nf4", bnb_4bit_compute_dtype=torch.bfloat16,
            bnb_4bit_use_double_quant=True, llm_int8_skip_modules=["ngram_embedding", "lm_head", "visual"],
            llm_int8_enable_fp32_cpu_offload=ngram_on_cpu,
        )
    # On unified memory (GB10) "cpu" saves nothing, and bnb would keep the CPU table in fp32 (~76 GB).
    device_map = {NGRAM: "cpu", "": gpu} if ngram_on_cpu else {"": gpu}
    # Named, never left to a default: batched_mm gathers one expert matrix per token and would need
    # hundreds of GB at an 8k row.
    return loader.from_pretrained(path, dtype=torch.bfloat16, device_map=device_map,
                                  experts_implementation=experts, **kw)


def pipeline_hooks(trainer, link):
    """Stage 1 steps when stage 0 steps, and every adapter stage 0 saves carries stage 1's LoRA."""
    import trl.trainer.async_grpo_trainer as agt

    class StageSync(TrainerCallback):
        def on_optimizer_step(self, args, state, control, **kwargs):
            pp_stage.remote_step(link, trainer.lr_scheduler.get_last_lr()[0], args.max_grad_norm)

        def on_save(self, args, state, control, **kwargs):
            ckpt = os.path.join(args.output_dir, f"checkpoint-{state.global_step}")
            if os.path.exists(os.path.join(ckpt, "adapter_model.safetensors")):
                pp_stage.merge_remote_lora(link, ckpt)

        def on_train_end(self, args, state, control, **kwargs):
            link.send_obj({"op": "stop"})

    save = agt.save_lora_adapter

    def save_both(model, accelerator, name, adapter_dir):
        out = save(model, accelerator, name, adapter_dir)
        if accelerator.is_main_process:
            pp_stage.merge_remote_lora(link, adapter_dir)
        return out

    agt.save_lora_adapter = save_both
    trainer.add_callback(StageSync())


def main(argv=None):
    a = build_parser().parse_args(argv)
    import torch
    from datasets import Dataset
    from peft import LoraConfig
    from transformers import AutoTokenizer
    from trl import AsyncGRPOConfig

    if a.workload == "letichat":
        tasks = letichat_tasks(a.split)
        if a.keep_ids:
            with open(a.keep_ids) as f:
                keep = set(json.load(f)["kept_ids"])
            tasks = [t for t in tasks if t["id"] in keep]
            if not tasks:
                sys.exit(f"--keep-ids {a.keep_ids}: no {a.split} task is kept")
        rows = [{"prompt": t["messages"], "task_id": t["id"], "kind": t["kind"]} for t in tasks]
    else:
        rows = tasklib.prompt_rows(tasklib.load_tasks(a.tasks_dir, a.split))
    dataset = Dataset.from_list(rows).shuffle(seed=0)
    tokenizer = AutoTokenizer.from_pretrained(a.model)
    config = AsyncGRPOConfig(
        output_dir=a.output_dir, save_strategy="steps", save_steps=a.save_steps, save_total_limit=3,
        per_device_train_batch_size=1, gradient_accumulation_steps=a.gradient_accumulation_steps,
        num_generations=a.num_generations, max_completion_length=a.max_completion_length,
        max_steps=a.max_steps, learning_rate=a.learning_rate, lr_scheduler_type="constant",
        temperature=a.temperature, top_p=1.0, top_k=0,
        chat_template_kwargs={"enable_thinking": False},
        max_concurrent_rollouts=a.max_inflight, max_staleness=a.max_staleness,
        vllm_server_base_url=a.vllm_url, token_budget=a.window,
        optim="adamw_torch", dtype="bfloat16", bf16=True,
        gradient_checkpointing=True, gradient_checkpointing_kwargs={"use_reentrant": False},
        logging_steps=1, report_to="none", seed=0,
    )
    peft_config = LoraConfig(r=a.lora_r, lora_alpha=a.lora_alpha,
                             target_modules=a.lora_target_modules.split(","), task_type="CAUSAL_LM")
    model_path = a.model
    if a.pipeline_split:
        model_path = pp_stage.stage0_copy(a.model, os.path.join(a.output_dir, f"serve-stage0-{a.pipeline_split}"),
                                          a.pipeline_split)
    if a.pipeline_split:
        model = pp_stage.load_stage0(model_path, f"cuda:{a.gpu}" if torch.cuda.is_available() else "cpu")
    else:
        model = load_model(model_path, a.load_in_4bit, a.gpu, a.ngram_device == "cpu")
    link = None
    if a.pipeline_split:
        link = pp_stage.Link(a.pipeline_master, 0, "cuda" if torch.cuda.is_available() else "cpu")
        pp_stage.attach(model, link)
    if a.ngram_buffer:
        ngram_as_buffers(model)
    letibot = {
        "workload": a.workload,
        "tasks_dir": a.tasks_dir, "split": a.split, "repo": a.repo, "work": a.work, "records": a.records,
        "vllm_url": a.vllm_url, "where": a.where, "verify_in": a.where, "vm_args": a.vm_arg,
        "harnessd": a.harnessd, "window": a.window, "w_eff": a.w_eff,
        "rollouts_log": os.path.join(a.output_dir, "rollouts.jsonl"),
    }
    trainer = LetibotAsyncGRPOTrainer(model=model, args=config, train_dataset=dataset, processing_class=tokenizer,
                                      peft_config=peft_config, letibot=letibot)
    trainer.add_callback(JsonlLog(os.path.join(a.output_dir, "train.jsonl")))
    if link is not None:
        pipeline_hooks(trainer, link)
    if (a.vllm_sync_to or a.vllm_sync_pull) and getattr(trainer, "vllm_client", None) is not None:
        sync_adapters_to(trainer, a.vllm_sync_to, trainer._lora_dir, a.vllm_sync_pull, a.sync_log)
    trainer.train(resume_from_checkpoint=a.resume_from_checkpoint)
    trainer.save_model()


if __name__ == "__main__":
    main()
