#!/usr/bin/env python3
"""Two-stage layer split of Qwen4 for LoRA training across two boxes (plan §11).

Stage 0 is the trainer's own model (embeddings, the n-gram table, layers [0, split), the final mixer,
norm and lm_head) with one stand-in layer that ships the hidden state to stage 1. Stage 1 holds
layers [split, N), runs them with their own LoRA, and returns the output; in backward it takes the
gradient and returns the input's. Only activations cross the link (8,192 tokens x 8,192 x 2 B = 128 MB),
never weights.

    stage 1:  pp_stage.py --model SERVE_COPY --split 12 --master 10.77.0.1:29500 [--device cuda]
    stage 0:  trl_letibot.py ... --pipeline-split 12 --pipeline-master 10.77.0.1:29500

The link is a private process group (TCPStore + NCCL, or Gloo on CPU), not torch's default group, so
accelerate on stage 0 still sees a world of one. Stage 1's optimizer steps when stage 0's does, after one
gradient clip over both stages; its LoRA tensors are merged into every adapter stage 0 saves, under the
layer numbers vLLM knows, and each checkpoint carries its optimizer state for resume. Its routers add
their statistics to the MoE load-balancing loss stage 0 computes.
"""
import argparse
import json
import os
import pickle
import sys
import time

import torch
import torch.distributed as dist
from torch.utils.checkpoint import checkpoint

LAYERS = "model.language_model.layers"
LORA_TARGETS = ["q_proj", "k_proj", "v_proj", "o_proj"]


# --- the link ------------------------------------------------------------------------------------

# Stage 1 idles in a recv whenever the trainer waits for rollouts, for minutes per step once most groups
# have no reward spread. NCCL's 10 min default killed stage 1 in such a wait; 2 h still ends a real hang.
LINK_TIMEOUT_S = int(os.environ.get("PP_LINK_TIMEOUT_S", "7200"))


class Link:
    """Point-to-point messages between the two stages over a private process group."""

    def __init__(self, master, rank, device, timeout_s=None):
        from datetime import timedelta

        host, port = master.rsplit(":", 1)
        store = dist.TCPStore(host, int(port), 2, rank == 0, wait_for_workers=True)
        self.device = torch.device(device)
        self.peer = 1 - rank
        self.timeout = timedelta(seconds=LINK_TIMEOUT_S if timeout_s is None else timeout_s)
        if self.device.type == "cuda":
            opts = dist.ProcessGroupNCCL.Options()
            opts._timeout = self.timeout
            self.pg = dist.ProcessGroupNCCL(store, rank, 2, opts)
        else:
            self.pg = dist.ProcessGroupGloo(store, rank, 2, self.timeout)

    def send_tensor(self, t):
        self.pg.send([t.contiguous().to(self.device)], self.peer, 0).wait()

    def recv_tensor(self, shape, dtype):
        t = torch.empty(shape, dtype=dtype, device=self.device)
        self.pg.recv([t], self.peer, 0).wait()
        return t

    def send_obj(self, obj):
        data = pickle.dumps(_to_cpu(obj))
        self.send_tensor(torch.tensor([len(data)], dtype=torch.int64))
        self.send_tensor(torch.frombuffer(bytearray(data), dtype=torch.uint8))

    def recv_obj(self):
        n = int(self.recv_tensor((1,), torch.int64).item())
        data = self.recv_tensor((n,), torch.uint8).cpu().numpy().tobytes()
        return pickle.loads(data)


def _to_cpu(x):
    if isinstance(x, torch.Tensor):
        return x.detach().cpu()
    if isinstance(x, (list, tuple)):
        return type(x)(_to_cpu(v) for v in x)
    if isinstance(x, dict):
        return {k: _to_cpu(v) for k, v in x.items()}
    return x


def _to(x, device):
    if isinstance(x, torch.Tensor):
        return x.to(device)
    if isinstance(x, (list, tuple)):
        return type(x)(_to(v, device) for v in x)
    if isinstance(x, dict):
        return {k: _to(v, device) for k, v in x.items()}
    return x


# --- stage configs -------------------------------------------------------------------------------

def stage_text_config(path, lo, hi):
    """The text config of layers [lo, hi): layer types sliced, PLE ids kept only when inside."""
    from transformers import AutoConfig

    cfg = AutoConfig.from_pretrained(path)
    t = cfg.get_text_config()
    t.layer_types = list(t.layer_types[lo:hi])
    t.num_hidden_layers = hi - lo
    t.ple_layer_ids = [i - lo for i in (t.ple_layer_ids or []) if lo < i <= hi]
    return cfg


def stage0_copy(src, dst, split):
    """A serve copy whose config has only layers [0, split): from_pretrained then skips the rest."""
    os.makedirs(dst, exist_ok=True)
    for name in os.listdir(src):
        if name != "config.json" and not os.path.exists(os.path.join(dst, name)):
            os.symlink(os.path.join(os.path.realpath(src), name), os.path.join(dst, name))
    with open(os.path.join(src, "config.json")) as f:
        cfg = json.load(f)
    t = cfg.get("text_config", cfg)
    t["layer_types"] = t["layer_types"][:split]
    t["num_hidden_layers"] = split
    with open(os.path.join(dst, "config.json"), "w") as f:
        json.dump(cfg, f, indent=2)
    return dst


def lora_config(r=32, alpha=64):
    from peft import LoraConfig

    return LoraConfig(r=r, lora_alpha=alpha, target_modules=LORA_TARGETS, lora_dropout=0.0)


# --- stage 1 -------------------------------------------------------------------------------------

def load_layers(path, lo, hi, device, dtype=torch.bfloat16, experts="grouped_mm"):
    """Layers [lo, hi) as a ModuleList, reading only their tensors from the shards."""
    from safetensors import safe_open
    from transformers.models.qwen4_exp import modeling_qwen4_exp as M

    cfg = stage_text_config(path, lo, hi).get_text_config()
    # Standalone layers get no dispatch from from_pretrained; name the attention kernel stage 0 uses.
    cfg._attn_implementation = "sdpa"
    cfg._experts_implementation = experts
    with torch.device("meta"):
        layers = torch.nn.ModuleList(M.Qwen4ExpTextDecoderLayer(cfg, i) for i in range(hi - lo))
    index = os.path.join(path, "model.safetensors.index.json")
    if os.path.exists(index):
        with open(index) as f:
            wmap = json.load(f)["weight_map"]
    else:
        with safe_open(os.path.join(path, "model.safetensors"), framework="pt", device="cpu") as f:
            wmap = dict.fromkeys(f.keys(), "model.safetensors")
    want = {}
    for i in range(hi - lo):
        prefix = f"{LAYERS}.{lo + i}."
        for k, shard in wmap.items():
            if k.startswith(prefix):
                want.setdefault(shard, []).append((k, f"{i}.{k[len(prefix):]}"))
    state = {}
    for shard, keys in want.items():
        with safe_open(os.path.join(path, shard), framework="pt", device="cpu") as f:
            for src, dst in keys:
                t = f.get_tensor(src)
                state[dst] = t.to(device=device, dtype=dtype) if t.is_floating_point() else t.to(device)
    _fuse_experts(state, device, dtype)
    missing = set(layers.state_dict()) - set(state)
    if missing:
        raise SystemExit(f"stage 1 is missing {len(missing)} tensors, e.g. {min(missing)}")
    layers.load_state_dict(state, assign=True)
    layers.text_config = cfg
    return layers


def _fuse_experts(state, device, dtype):
    """A checkpoint written by save_pretrained stores experts one by one; the module wants them fused:
    gate_up_proj [E, 2I, H] (gate then up) and down_proj [E, H, I]. The released checkpoint is already fused."""
    import re

    per = {}
    for k in list(state):
        m = re.match(r"(\d+\.mlp\.experts)\.(\d+)\.(gate_proj|up_proj|down_proj)\.weight$", k)
        if m:
            per.setdefault(m.group(1), {}).setdefault(int(m.group(2)), {})[m.group(3)] = state.pop(k)
    for prefix, experts in per.items():
        idx = sorted(experts)
        state[f"{prefix}.gate_up_proj"] = torch.stack(
            [torch.cat([experts[e]["gate_proj"], experts[e]["up_proj"]], 0) for e in idx])
        state[f"{prefix}.down_proj"] = torch.stack([experts[e]["down_proj"] for e in idx])


class Stage1:
    def __init__(self, layers, link, lo, lr_default=2e-5):
        from peft import inject_adapter_in_model

        for p in layers.parameters():
            p.requires_grad_(False)
        self.layers = inject_adapter_in_model(lora_config(), layers)
        self.lora = [p for n, p in self.layers.named_parameters() if "lora_" in n]
        # Stage 0's get_peft_model keeps adapters in fp32; bf16 LoRA weights would drop small AdamW steps.
        for p in self.lora:
            p.data = p.data.float()
            p.requires_grad_(True)
        self.opt = torch.optim.AdamW(self.lora, lr=lr_default, weight_decay=0.0)
        self.link = link
        self.lo = lo
        self.graphs = {}
        self.cfg = layers.text_config
        self.tree_patched = False
        # Router logits of this stage's layers, collected only during a forward that asks for them
        # (never during the checkpoint recompute in backward).
        self._routers = None
        for layer in self.layers:
            gate = getattr(getattr(layer, "mlp", None), "gate", None)
            if gate is not None:
                gate.register_forward_hook(self._record_router)

    def _record_router(self, module, args, output):
        if self._routers is not None:
            self._routers.append(output[0] if isinstance(output, tuple) else output)

    def match_backend(self, meta):
        """Stage 0's attention kernel and SDPA flags, and TRL's tree packing patches: the trainer applies
        them in its own process only, so stage 1 repeats what AsyncGRPOTrainer.__init__ does."""
        impl = meta.get("attn_implementation")
        tree = "tree_kv_index" in meta.get("kwargs", {})
        if (tree or impl == "tree_fa3") and not self.tree_patched:
            from types import SimpleNamespace

            from trl.kernels.tree_qwen4_exp import patch_tree_qwen4_exp
            from trl.trainer.async_grpo_trainer import patch_tree_recurrent, register_tree_attention

            register_tree_attention()
            types = set(self.cfg.layer_types) - {"full_attention", "sliding_attention", "moe", "mlp"}
            recurrent = types - {"indexed_attention"}
            if recurrent and not patch_tree_recurrent(self.layers[0], *recurrent):
                raise SystemExit(f"stage 1: TRL cannot route {sorted(recurrent)} layers along the tree")
            if "indexed_attention" in types and not patch_tree_qwen4_exp(SimpleNamespace(config=self.cfg)):
                raise SystemExit("stage 1: TRL cannot route indexed attention along the tree")
            self.tree_patched = True
        if impl and impl != self.cfg._attn_implementation:
            self.cfg._attn_implementation = impl
            print(f"stage 1: attention {impl}", file=sys.stderr, flush=True)
        if "cudnn_sdp" in meta and self.link.device.type == "cuda":
            torch.backends.cuda.enable_cudnn_sdp(meta["cudnn_sdp"])

    def run(self, hidden, meta, grad):
        self.match_backend(meta)
        kw = {"position_embeddings": meta["position_embeddings"], "attention_mask": meta.get("attention_mask"),
              "conv_mask": meta.get("conv_mask"), "cache": None, "ple_input_ids": None, **meta.get("kwargs", {})}
        if "tree_kv_index" in kw:
            # What TRL's patched text-model forward adds on stage 0: the paths every layer reads.
            from trl.kernels.tree_qwen4_exp import Qwen4ExpTree

            kw["tree_qwen4_exp"] = Qwen4ExpTree(kw["tree_cu_seqlens_q"], kw["tree_segment_parents"],
                                                kw["tree_kv_index"], kw["tree_cu_seqlens_k"])
        # Stage 0 runs under the trainer's autocast; its layers are only correct under the same one.
        # Non-reentrant checkpoint restores this autocast state for the backward recompute.
        amp = meta.get("autocast")
        want = meta.get("router_stats")
        if want:
            self._routers = []
        try:
            with torch.autocast(self.link.device.type, dtype=amp or torch.bfloat16, enabled=amp is not None):
                h = hidden
                for layer in self.layers:
                    h = checkpoint(layer, h, use_reentrant=False, **kw) if grad else layer(h, **kw)
                stats = None
                if want and self._routers:
                    stats = router_stats(self._routers, want["num_experts"], want["top_k"])
        finally:
            self._routers = None
        return h, stats

    def _log(self, op, t0, **kw):
        """One line per forward and backward: shape, seconds and the CUDA peak since the last line."""
        row = {"ts": round(time.time(), 3), "op": op, "s": round(time.monotonic() - t0, 2), **kw}
        if self.link.device.type == "cuda":
            torch.cuda.synchronize()
            row["peak_gib"] = round(torch.cuda.max_memory_allocated() / 2**30, 2)
            row["reserved_gib"] = round(torch.cuda.memory_reserved() / 2**30, 2)
            torch.cuda.reset_peak_memory_stats()
        print(json.dumps(row), file=sys.stderr, flush=True)

    def serve(self):
        dev = self.link.device
        while True:
            cmd = self.link.recv_obj()
            op = cmd["op"]
            t0 = time.monotonic()
            if op == "fwd":
                hidden = self.link.recv_tensor(cmd["shape"], cmd["dtype"])
                meta = _to(cmd["meta"], dev)
                if cmd["grad"]:
                    hidden.requires_grad_(True)
                    with torch.enable_grad():
                        out, stats = self.run(hidden, meta, True)
                    self.graphs[cmd["mb"]] = (hidden, out, stats[1] if stats else None)
                else:
                    with torch.no_grad():
                        out, stats = self.run(hidden, meta, False)
                self.link.send_obj({"shape": tuple(out.shape), "dtype": out.dtype,
                                    "router": None if stats is None else (stats[0], stats[2])})
                self.link.send_tensor(out.detach())
                if stats is not None:
                    self.link.send_tensor(stats[1].detach())
                self._log("fwd", t0, mb=cmd["mb"], grad=cmd["grad"], shape=list(cmd["shape"]),
                          dtype=str(cmd["dtype"]).removeprefix("torch."), held=len(self.graphs))
            elif op == "bwd":
                hidden, out, prob_sum = self.graphs.pop(cmd["mb"])
                grad = self.link.recv_tensor(out.shape, out.dtype)
                if prob_sum is None:
                    out.backward(grad)
                else:
                    grad_p = self.link.recv_tensor(prob_sum.shape, prob_sum.dtype)
                    torch.autograd.backward([out, prob_sum], [grad, grad_p])
                self.link.send_tensor(hidden.grad.to(hidden.dtype))
                self._log("bwd", t0, mb=cmd["mb"], held=len(self.graphs))
            elif op == "drop":
                self.graphs.pop(cmd["mb"], None)
            elif op == "norms":
                grads = [p.grad for p in self.lora if p.grad is not None]
                norms = torch.stack([torch.linalg.vector_norm(g, 2.0) for g in grads]) if grads else torch.zeros(0)
                self.link.send_obj(norms)
            elif op == "clip":
                grads = [p.grad for p in self.lora if p.grad is not None]
                if grads:
                    torch._foreach_mul_(grads, cmd["coef"].to(grads[0].device))
            elif op == "step":
                for g in self.opt.param_groups:
                    g["lr"] = cmd["lr"]
                self.opt.step()
                self.opt.zero_grad(set_to_none=True)
                self.graphs.clear()
            elif op == "zero":
                self.opt.zero_grad(set_to_none=True)
            elif op == "state":
                self.link.send_obj(self.lora_state())
            elif op == "grads":
                self.link.send_obj(self.lora_state(grads=True))
            elif op == "load":
                self.load_lora_state(cmd["state"])
            elif op == "save_state":
                self.link.send_obj(self.full_state())
            elif op == "load_state":
                self.link.send_obj(self.load_full_state(cmd["state"]))
            elif op == "stop":
                return

    def lora_state(self, grads=False):
        """LoRA tensors (or their gradients) under the names stage 0's PEFT save uses, original layer numbers."""
        out = {}
        for n, p in self.layers.named_parameters():
            if "lora_" not in n:
                continue
            i, rest = n.split(".", 1)
            rest = rest.replace(".default", "")
            t = p.grad if grads else p
            if t is not None:
                out[f"base_model.model.{LAYERS}.{self.lo + int(i)}.{rest}"] = t.detach().cpu().clone()
        return out

    def full_state(self):
        """What a resumed stage 1 needs to take the next step exactly as this one would: LoRA, AdamW, RNG."""
        rng = {"cpu": torch.get_rng_state()}
        if self.link.device.type == "cuda":
            rng["cuda"] = torch.cuda.get_rng_state_all()
        return {"lora": self.lora_state(), "optimizer": self.opt.state_dict(), "rng": rng}

    def load_full_state(self, state):
        n = self.load_lora_state(state["lora"])
        self.opt.load_state_dict(state["optimizer"])
        torch.set_rng_state(state["rng"]["cpu"])
        if "cuda" in state["rng"] and self.link.device.type == "cuda":
            torch.cuda.set_rng_state_all(state["rng"]["cuda"])
        return {"lora": n, "optimizer": len(self.opt.state)}

    def load_lora_state(self, state):
        own = {}
        for k, v in state.items():
            tail = k.split(f"{LAYERS}.", 1)[1]
            idx, rest = tail.split(".", 1)
            i = int(idx) - self.lo
            if 0 <= i < len(self.layers):
                parts = rest.rsplit(".", 1)
                own[f"{i}.{parts[0]}.default.{parts[1]}"] = v
        names = dict(self.layers.named_parameters())
        for k, v in own.items():
            names[k].data.copy_(v)
        return len(own)


# --- stage 0 -------------------------------------------------------------------------------------

def load_stage0(copy, device, dtype=torch.bfloat16, experts="grouped_mm"):
    """Stage 0's model from a stage-0 copy (config stops at the split), built uninitialized on its device
    and filled one tensor at a time, one shard open at a time. The peak is the model plus one tensor;
    from_pretrained's mmap staging took spark1 to 108 GB for a 69 GB model."""
    from safetensors import safe_open
    from transformers import AutoConfig, AutoModelForImageTextToText
    from transformers.initialization import no_init_weights

    cfg = AutoConfig.from_pretrained(copy)
    with torch.device(device), no_init_weights():
        model = AutoModelForImageTextToText.from_config(cfg, dtype=dtype, attn_implementation="sdpa",
                                                         experts_implementation=experts)
    index = os.path.join(copy, "model.safetensors.index.json")
    if os.path.exists(index):
        with open(index) as f:
            wmap = json.load(f)["weight_map"]
    else:
        with safe_open(os.path.join(copy, "model.safetensors"), framework="pt", device="cpu") as f:
            wmap = dict.fromkeys(f.keys(), "model.safetensors")
    own = model.state_dict(keep_vars=True)
    by_shard, fused = {}, {}
    for name in own:
        if name in wmap:
            by_shard.setdefault(wmap[name], []).append(name)
    loaded = set()
    with torch.no_grad():
        for shard in sorted(by_shard):
            with safe_open(os.path.join(copy, shard), framework="pt", device="cpu") as f:
                for name in by_shard[shard]:
                    t = f.get_tensor(name)
                    own[name].copy_(t.to(own[name].dtype) if t.is_floating_point() else t)
                    loaded.add(name)
                    del t
        # The n-gram table is one Parameter here and split_ngram_parts shards in the checkpoint, in row order.
        for name in own:
            if name in loaded or not name.endswith(".weight"):
                continue
            stem = name[: -len(".weight")]
            parts = sorted((k for k in wmap if k.startswith(stem + ".shard_") and k.endswith(".weight")),
                           key=lambda k: int(k[len(stem) + len(".shard_"):].split(".")[0]))
            if not parts:
                continue
            row = 0
            for k in parts:
                with safe_open(os.path.join(copy, wmap[k]), framework="pt", device="cpu") as f:
                    t = f.get_tensor(k)
                own[name][row:row + t.shape[0]].copy_(t.to(own[name].dtype))
                row += t.shape[0]
                del t
            if row != own[name].shape[0]:
                raise SystemExit(f"{name}: shards give {row} rows, the table has {own[name].shape[0]}")
            loaded.add(name)
        # A checkpoint written by save_pretrained keeps experts one by one (the tiny test model).
        for shard in sorted(set(wmap.values())):
            with safe_open(os.path.join(copy, shard), framework="pt", device="cpu") as f:
                for k in f.keys():  # noqa: SIM118 - safe_open is not a dict
                    m = _EXPERT.match(k)
                    if m and f"{m.group(1)}.gate_up_proj" in own:
                        fused.setdefault(m.group(1), {}).setdefault(int(m.group(2)), {})[m.group(3)] = f.get_tensor(k)
        for prefix, experts_ in fused.items():
            idx = sorted(experts_)
            own[f"{prefix}.gate_up_proj"].copy_(torch.stack(
                [torch.cat([experts_[e]["gate_proj"], experts_[e]["up_proj"]], 0) for e in idx]))
            own[f"{prefix}.down_proj"].copy_(torch.stack([experts_[e]["down_proj"] for e in idx]))
            loaded |= {f"{prefix}.gate_up_proj", f"{prefix}.down_proj"}
    missing = sorted(set(model.state_dict()) - loaded)
    if missing:
        raise SystemExit(f"stage 0 is missing {len(missing)} tensors, e.g. {missing[0]}")
    return model


_EXPERT = __import__("re").compile(r"(.+\.mlp\.experts)\.(\d+)\.(gate_proj|up_proj|down_proj)\.weight$")

class _Remote(torch.autograd.Function):
    """Stage 1 as one autograd node: hidden in, hidden out, plus its routers' probability sums when the
    forward asks for router logits (their gradient goes back with the hidden state's)."""

    @staticmethod
    def forward(ctx, hidden, stage):
        ctx.stage, ctx.mb = stage, stage._fwd(hidden, grad=True)
        ctx.in_shape, ctx.in_dtype, ctx.out_dtype = hidden.shape, hidden.dtype, stage._last.dtype
        ctx.router = stage._router is not None
        prob_sum = stage._router[1] if ctx.router else hidden.new_zeros(0)
        return stage._last, prob_sum

    @staticmethod
    def backward(ctx, grad, grad_p):
        link = ctx.stage.link
        link.send_obj({"op": "bwd", "mb": ctx.mb})
        link.send_tensor(grad.to(ctx.out_dtype))
        if ctx.router:
            link.send_tensor(grad_p.float())
        return link.recv_tensor(ctx.in_shape, ctx.in_dtype), None


# Stage 1's router statistics of the latest forward, for the next load-balancing loss on stage 0.
_REMOTE_ROUTER = []


def router_stats(logits, num_experts, top_k):
    """Per-expert top-k counts, routing probability sums and row count over layers: the sums Mixtral's
    load_balancing_loss_func builds (no padding mask), which add across stages where the loss does not."""
    dev = logits[0].device
    histc_dtype = torch.float32 if dev.type in ("cpu", "mps") else torch.int32
    tok = torch.zeros(num_experts, dtype=torch.float32, device=dev)
    prob = torch.zeros(num_experts, dtype=torch.float32, device=dev)
    rows = 0.0
    for gate in logits:
        weights = torch.nn.functional.softmax(gate.to(dev), dim=-1)
        _, sel = torch.topk(weights, top_k, dim=-1)
        tok = tok + torch.histc(sel.reshape(-1).to(histc_dtype), bins=num_experts, min=0, max=num_experts)
        prob = prob + weights.float().sum(dim=0)
        rows = rows + weights.shape[0]
    return tok, prob, rows


def _balancing_loss_with_remote(original):
    def loss(gate_logits, num_experts=None, top_k=2, attention_mask=None):
        remote = _REMOTE_ROUTER.pop() if _REMOTE_ROUTER else None
        if remote is None or gate_logits is None or not isinstance(gate_logits, tuple):
            return original(gate_logits, num_experts, top_k, attention_mask)
        if attention_mask is not None and not bool(attention_mask.all()):
            raise RuntimeError("pp_stage: the split load-balancing loss assumes no padding (TRL packs rows)")
        tok, prob, rows = router_stats(gate_logits, num_experts, top_k)
        r_tok, r_prob, r_rows = remote
        tok, prob, rows = tok + r_tok.to(tok.device), prob + r_prob.to(prob.device), rows + r_rows
        return torch.sum((tok / rows) * (prob / rows).unsqueeze(0)) * num_experts

    loss.pp_remote = True
    return loss


def patch_balancing_loss():
    """Route stage 1's router statistics into the MoE load-balancing loss: TRL's fused head calls Mixtral's,
    the model's own forward its module copy. Both are looked up at call time."""
    import importlib

    for name in ("transformers.models.mixtral.modeling_mixtral", "transformers.models.qwen4_exp.modeling_qwen4_exp"):
        mod = importlib.import_module(name)
        fn = getattr(mod, "load_balancing_loss_func", None)
        if fn is not None and not getattr(fn, "pp_remote", False):
            mod.load_balancing_loss_func = _balancing_loss_with_remote(fn)


class RemoteStage(torch.nn.Module):
    """Stands in for layers [split, N) in stage 0's layer list."""

    def __init__(self, link, config):
        super().__init__()
        self.link = link
        self._text_config = config
        self._mb = 0
        self._last = None
        self._router = None
        self._dropped = set()

    def _fwd(self, hidden, grad):
        self._mb += 1
        meta = dict(self._meta)
        dev = hidden.device.type
        meta["autocast"] = torch.get_autocast_dtype(dev) if torch.is_autocast_enabled(dev) else None
        meta["attn_implementation"] = self._text_config._attn_implementation
        if dev == "cuda":
            meta["cudnn_sdp"] = torch.backends.cuda.cudnn_sdp_enabled()
        self.link.send_obj({"op": "fwd", "mb": self._mb, "grad": grad, "shape": tuple(hidden.shape),
                            "dtype": hidden.dtype, "meta": meta})
        self.link.send_tensor(hidden.detach())
        # Stage 1's output dtype follows its autocast, not the input's.
        head = self.link.recv_obj()
        self._last = self.link.recv_tensor(head["shape"], head["dtype"])
        self._router = None
        if head.get("router") is not None:
            tok, rows = head["router"]
            prob = self.link.recv_tensor((tok.shape[0],), torch.float32)
            self._router = (tok.to(self._last.device), prob, rows)
        return self._mb

    def forward(self, hidden_states, position_embeddings=None, attention_mask=None, conv_mask=None, cache=None,
                ple_input_ids=None, **kwargs):
        from transformers.utils.output_capturing import _active_collector

        # Layer kwargs stage 1's layers act on: TRL's tree packing tensors. Its path object is rebuilt there.
        tree = {k: v for k, v in kwargs.items() if k.startswith("tree_") and k != "tree_qwen4_exp"}
        kwargs.pop("tree_qwen4_exp", None)
        kwargs.pop("output_router_logits", None)
        dropped = set(kwargs) - set(tree) - self._dropped
        if dropped:
            self._dropped |= dropped
            print(f"pp_stage: not sent to stage 1: {sorted(dropped)}", file=sys.stderr, flush=True)
        self._meta = {"position_embeddings": position_embeddings, "attention_mask": attention_mask,
                      "conv_mask": conv_mask, "kwargs": tree}
        # The model's forward records router logits for the load-balancing loss: stage 1's layers add theirs
        # as statistics, which the patched loss function picks up.
        collector = _active_collector.get()
        _REMOTE_ROUTER.clear()
        if collector is not None and "router_logits" in collector:
            cfg = self._text_config
            self._meta["router_stats"] = {"num_experts": cfg.num_experts, "top_k": cfg.num_experts_per_tok}
        if torch.is_grad_enabled() and hidden_states.requires_grad:
            out, prob = _Remote.apply(hidden_states, self)
            if self._router is not None:
                _REMOTE_ROUTER.append((self._router[0], prob, self._router[2]))
            return out
        self._fwd(hidden_states, grad=False)
        if self._router is not None:
            _REMOTE_ROUTER.append(self._router)
        return self._last


def attach(model, link):
    """Append the remote stage to a stage-0 model loaded with layers [0, split)."""
    text = model.model.language_model if hasattr(model.model, "language_model") else model.model
    text.layers.append(RemoteStage(link, text.config))
    text.config.num_hidden_layers = len(text.layers)
    patch_balancing_loss()
    return text.layers[-1]


def remote_step(link, lr):
    link.send_obj({"op": "step", "lr": lr})


def clip_grad_norm_global(params, link, max_norm):
    """torch's clip_grad_norm_ over both stages' gradients: one norm, one coefficient for both."""
    grads = [p.grad for p in params if p.grad is not None]
    dev = grads[0].device if grads else torch.device("cpu")
    local = torch.stack([torch.linalg.vector_norm(g, 2.0) for g in grads]) if grads else torch.zeros(0)
    link.send_obj({"op": "norms"})
    remote = link.recv_obj().to(dev)
    total = torch.linalg.vector_norm(torch.cat([local.to(dev).float(), remote.float()]), 2.0)
    coef = torch.clamp(max_norm / (total + 1e-6), max=1.0)
    if grads:
        torch._foreach_mul_(grads, coef.to(grads[0].device))
    link.send_obj({"op": "clip", "coef": coef})
    return total


STAGE1_STATE = "stage1_state.pt"


def save_remote_state(link, ckpt_dir):
    """Stage 1's LoRA, AdamW state and RNG into the checkpoint stage 0 just wrote."""
    link.send_obj({"op": "save_state"})
    state = link.recv_obj()
    path = os.path.join(ckpt_dir, STAGE1_STATE)
    torch.save(state, path + ".part")
    os.replace(path + ".part", path)
    return path


def load_remote_state(link, ckpt_dir):
    """Restore stage 1 from a checkpoint. One written before stage1_state.pt existed still has stage 1's
    LoRA in its adapter: that is loaded and AdamW starts fresh on stage 1, with a warning."""
    path = os.path.join(ckpt_dir, STAGE1_STATE)
    if os.path.exists(path):
        link.send_obj({"op": "load_state", "state": torch.load(path, weights_only=False)})
        got = link.recv_obj()
        if not got["lora"]:
            raise SystemExit(f"{path}: no stage 1 LoRA tensor matched")
        print(f"pp_stage: stage 1 resumed from {path}: {got}", file=sys.stderr, flush=True)
        return got
    from safetensors.torch import load_file

    adapter = load_file(os.path.join(ckpt_dir, "adapter_model.safetensors"))
    link.send_obj({"op": "load", "state": adapter})
    print(f"pp_stage: {ckpt_dir} has no {STAGE1_STATE}: stage 1 LoRA loaded from the adapter, its AdamW "
          "state starts fresh", file=sys.stderr, flush=True)
    return {"lora": None, "optimizer": 0}


def pipeline_hooks(trainer, link):
    """Stage 1 follows the trainer: one global gradient clip over both stages, a step on every optimizer
    step, its LoRA in every checkpoint adapter plus its full state beside it, and back from a checkpoint
    on resume."""
    from transformers import TrainerCallback

    def clip(model):
        trainer.accelerator.unscale_gradients()
        params = [p for p in model.parameters() if p.requires_grad]
        return clip_grad_norm_global(params, link, trainer.args.max_grad_norm)

    load = trainer._load_from_checkpoint

    def load_both(resume_from_checkpoint, model=None):
        load(resume_from_checkpoint, model)
        load_remote_state(link, resume_from_checkpoint)

    trainer._clip_grad_norm = clip
    trainer._load_from_checkpoint = load_both

    class StageSync(TrainerCallback):
        def on_optimizer_step(self, args, state, control, **kwargs):
            remote_step(link, trainer.lr_scheduler.get_last_lr()[0])

        def on_save(self, args, state, control, **kwargs):
            ckpt = os.path.join(args.output_dir, f"checkpoint-{state.global_step}")
            if os.path.exists(os.path.join(ckpt, "adapter_model.safetensors")):
                merge_remote_lora(link, ckpt)
                save_remote_state(link, ckpt)

        def on_train_end(self, args, state, control, **kwargs):
            link.send_obj({"op": "stop"})

    trainer.add_callback(StageSync())


def merge_remote_lora(link, adapter_dir):
    """Add stage 1's LoRA tensors to the adapter stage 0 just saved."""
    from safetensors.torch import load_file, save_file

    link.send_obj({"op": "state"})
    remote = link.recv_obj()
    path = os.path.join(adapter_dir, "adapter_model.safetensors")
    own = load_file(path)
    own.update(remote)
    save_file(own, path + ".part", metadata={"format": "pt"})
    os.replace(path + ".part", path)
    return len(remote)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--model", required=True)
    ap.add_argument("--split", type=int, required=True)
    ap.add_argument("--layers-end", type=int, help="default: all of the model's layers")
    ap.add_argument("--master", required=True, help="stage 0's HOST:PORT on the stage link")
    ap.add_argument("--device", default="cuda" if torch.cuda.is_available() else "cpu")
    ap.add_argument("--dtype", default="bfloat16")
    ap.add_argument("--experts", default="grouped_mm", choices=("grouped_mm", "eager"))
    ap.add_argument("--cuda-fraction", type=float, default=0.0,
                    help="PyTorch's own cap on CUDA memory, a second fence besides the cgroup")
    a = ap.parse_args(argv)
    from transformers import AutoConfig

    end = a.layers_end or AutoConfig.from_pretrained(a.model).get_text_config().num_hidden_layers
    dev = torch.device(a.device, 0) if a.device == "cuda" else torch.device("cpu")
    if a.cuda_fraction and dev.type == "cuda":
        torch.cuda.set_per_process_memory_fraction(a.cuda_fraction, dev)
    layers = load_layers(a.model, a.split, end, dev, getattr(torch, a.dtype), a.experts)
    print(f"stage 1: layers {a.split}-{end - 1} loaded on {dev}", file=sys.stderr, flush=True)
    link = Link(a.master, 1, a.device)
    print(f"stage 1: link timeout {link.pg.options._timeout.total_seconds():.0f} s", file=sys.stderr, flush=True)
    Stage1(layers, link, a.split).serve()
    return 0


if __name__ == "__main__":
    sys.exit(main())
