"""From proxy records to training turns, and the rollout's reward.

A turn is one model call: the prompt ids the sampler saw, the ids it produced, their logprobs and a
mask (1 = trained on). This is TRL's `TurnRecord`; TRL builds the training rows from the turns and
splits a row where a prompt does not extend the previous turn (compaction, a re-rendered history).
"""
import json
import math
import os

W_TOOL_EFFICIENCY = 0.1
TOOL_BUDGET = 30.0


class CaptureError(ValueError):
    """A record that cannot be trained on."""


def load_records(path):
    try:
        with open(path) as f:
            recs = [json.loads(line) for line in f if line.strip()]
    except FileNotFoundError:
        return []
    return sorted(recs, key=lambda r: r["call"])


def turns(records):
    """Training turns from a session's records, in call order. A record the proxy flagged is an error."""
    out = []
    for r in records:
        # A call the sampler refused produced no tokens; letibot retried it or the run failed.
        if r.get("status", 200) != 200:
            continue
        if not r.get("capture_ok"):
            raise CaptureError(f"call {r.get('call')}: {'; '.join(r.get('problems') or ['not captured'])}")
        ids, lps = r["completion_token_ids"], r["logprobs"]
        if len(ids) != len(lps) or not ids:
            raise CaptureError(f"call {r['call']}: {len(lps)} logprobs for {len(ids)} tokens")
        if any(lp is None or not math.isfinite(lp) for lp in lps):
            raise CaptureError(f"call {r['call']}: a logprob is not finite")
        out.append(
            {
                "prompt_ids": list(r["prompt_token_ids"]),
                "output_ids": list(ids),
                "output_log_probs": [float(x) for x in lps],
                "output_mask": [1] * len(ids),
            }
        )
    return out


def segments(ts):
    """How many training rows the turns make: a new row starts where the prompt does not extend the
    previous prompt plus its output (compaction, or a template that re-renders history)."""
    n, prev = 0, None
    for t in ts:
        if prev is None or t["prompt_ids"][: len(prev)] != prev:
            n += 1
        prev = t["prompt_ids"] + t["output_ids"]
    return n


def tool_efficiency(tool_calls, budget=TOOL_BUDGET):
    if tool_calls is None:
        return None
    return min(1.0, max(0.0, 1.0 - tool_calls / budget))


def reward(passed, tool_calls, generated_tokens=0, w_eff=W_TOOL_EFFICIENCY, tool_budget=TOOL_BUDGET,
           w_len=0.0, length_budget=32768):
    """verifier 0/1; on a pass, + w_eff * clip(1 - calls/budget, 0, 1) - w_len * min(1, tokens/L).
    `passed` None is an unscorable rollout and gives None."""
    if passed is None:
        return None
    r = 1.0 if passed else 0.0
    if passed:
        eff = tool_efficiency(tool_calls, tool_budget)
        if eff is not None and w_eff:
            r += w_eff * eff
        if w_len:
            r -= w_len * min(1.0, generated_tokens / length_budget)
    return r


def unscorable(summary, records, verified):
    """Why a rollout says nothing about the model, or None. Such rollouts are dropped, not scored 0:
    the harness or the sampler failed, not the policy."""
    if not records:
        return "no model calls"
    if verified is None:
        return "the verifier did not run"
    early = [r for r in records[:2] if r.get("status", 200) != 200]
    if early:
        return f"the sampler failed on call {early[0]['call']}"
    if summary is None:
        return "no summary"
    if summary.get("failed_steps") and summary.get("model_calls", len(records)) <= 2:
        return "the harness failed within the first two model calls"
    return None


def completion_messages(records):
    """The assistant side of a rollout, as messages: what TRL logs and passes to reward functions."""
    out = []
    for r in records:
        msg = {"role": "assistant", "content": r.get("text") or ""}
        if r.get("tool_calls"):
            msg["tool_calls"] = [
                {"type": "function", "function": {"name": t["name"], "arguments": t["arguments"]}}
                for t in r["tool_calls"]
            ]
        out.append(msg)
    return out


def records_path(records_dir, session):
    safe = "".join(c if c.isalnum() or c in "-_." else "_" for c in session) or "_"
    return os.path.join(records_dir, f"{safe}.jsonl")
