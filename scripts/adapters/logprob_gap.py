#!/usr/bin/env python3
"""Gate G1a's logprob gap: the trainer's logprobs of the tokens vLLM sampled, against vLLM's own.

    logprob_gap.py --model SERVE_COPY --records DIR [--load-in-4bit] [--temperature 0.8] [--max-calls 20]

Reads proxy records (prompt ids, sampled ids, sampler logprobs), runs the trainer's model over
prompt + completion, and prints the mean and p95 of |trainer - sampler| per token. The sampler's
logprobs are vLLM's processed ones (after temperature), so the trainer's logits are divided by the
same temperature. The plan accepts a mean gap up to 0.1.
"""
import argparse
import glob
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import capture


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--model", required=True)
    ap.add_argument("--records", required=True)
    ap.add_argument("--load-in-4bit", action="store_true")
    ap.add_argument("--temperature", type=float, default=0.8)
    ap.add_argument("--max-calls", type=int, default=20)
    ap.add_argument("--gpu", type=int, default=0)
    ap.add_argument("--ngram-device", choices=("cpu", "gpu"), default="cpu")
    ap.add_argument("--out", help="append the result to this gap.jsonl")
    a = ap.parse_args(argv)
    import torch
    from trl_letibot import load_model

    recs = []
    for path in sorted(glob.glob(os.path.join(a.records, "*.jsonl"))):
        recs += [r for r in capture.load_records(path) if r.get("capture_ok")]
    recs = recs[: a.max_calls]
    if not recs:
        sys.exit("no captured records")
    model = load_model(a.model, a.load_in_4bit, a.gpu, a.ngram_device == "cpu").eval()
    diffs = []
    with torch.no_grad():
        for r in recs:
            ids = r["prompt_token_ids"] + r["completion_token_ids"]
            x = torch.tensor([ids], device=f"cuda:{a.gpu}")
            logits = model(input_ids=x).logits[0, len(r["prompt_token_ids"]) - 1 : -1].float() / a.temperature
            lp = torch.log_softmax(logits, -1).gather(-1, x[0, len(r["prompt_token_ids"]) :, None])[:, 0]
            diffs += (lp.cpu() - torch.tensor(r["logprobs"])).abs().tolist()
    diffs.sort()
    out = {"calls": len(recs), "tokens": len(diffs), "mean_abs": sum(diffs) / len(diffs),
           "p95_abs": diffs[int(0.95 * (len(diffs) - 1))], "max_abs": diffs[-1], "four_bit": a.load_in_4bit}
    out["ts"] = time.time()
    print(json.dumps(out))
    if a.out:
        with open(a.out, "a") as f:
            f.write(json.dumps(out) + "\n")
    return 0 if out["mean_abs"] <= 0.1 else 1


if __name__ == "__main__":
    sys.exit(main())
