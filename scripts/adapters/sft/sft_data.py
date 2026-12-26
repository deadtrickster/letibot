#!/usr/bin/env python3
"""Token ids and labels for the tool-use SFT: the prompt is masked, the target turn is learned up to and
including `<|im_end|>`, and cut or elided strings inside it are masked.

    sft_data.py MODEL_DIR SCHEMAS.json DATA.jsonl [--max-len 4096]   # length and mask report, CPU only
"""
import argparse
import json
import os
import statistics
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tooluse_format as tf  # noqa: E402

IGNORE = -100


def render(row, tok, schemas):
    msgs = tf.for_template(tf.messages(row))
    tgt = tf.for_template([tf.target(row)])[0]
    tools = tf.tools_for(row, schemas)
    prompt = tok.apply_chat_template(msgs, tools=tools, tokenize=False, add_generation_prompt=True,
                                     enable_thinking=False)
    full = tok.apply_chat_template(msgs + [tgt], tools=tools, tokenize=False, enable_thinking=False)
    if not full.startswith(prompt):
        raise ValueError(f"row {row['id']}: the prompt is not a prefix of the full chat")
    end = full.index("<|im_end|>", len(prompt)) + len("<|im_end|>")
    return prompt, full[:end]


def encode(row, tok, schemas, max_len):
    """None when the row is longer than max_len tokens."""
    prompt, full = render(row, tok, schemas)
    enc = tok(full, add_special_tokens=False, return_offsets_mapping=True)
    ids, offs = enc["input_ids"], enc["offset_mapping"]
    if len(ids) > max_len:
        return None
    start = len(prompt)
    skip = []
    for span in tf.masked_spans(row):
        i = full.find(span, start)
        while i >= 0:
            skip.append((i, i + len(span)))
            i = full.find(span, i + len(span))
    labels, masked = [], 0
    for t, (a, b) in zip(ids, offs):
        if b <= start:
            labels.append(IGNORE)
        elif any(a < e and b > s for s, e in skip):
            labels.append(IGNORE)
            masked += 1
        else:
            labels.append(t)
    n_target = sum(1 for a, b in offs if b > start)
    return {"id": row["id"], "kind": tf.kind(row), "tool": tf.target_tool(row), "input_ids": ids, "labels": labels,
            "n_tokens": len(ids), "n_target": n_target, "n_masked": masked}


def load(path, tok, schemas, max_len):
    rows = [json.loads(x) for x in open(path, encoding="utf-8")]
    out, dropped = [], []
    for r in rows:
        e = encode(r, tok, schemas, max_len)
        if e is None:
            dropped.append(r["id"])
        elif all(x == IGNORE for x in e["labels"]):
            dropped.append(r["id"])
        else:
            out.append(e)
    return out, dropped


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("schemas")
    ap.add_argument("data")
    ap.add_argument("--max-len", type=int, default=4096)
    a = ap.parse_args(argv)
    from transformers import AutoTokenizer

    tok = AutoTokenizer.from_pretrained(a.model)
    schemas = json.load(open(a.schemas))["tools"]
    ex, dropped = load(a.data, tok, schemas, a.max_len)
    n = [e["n_tokens"] for e in ex]
    tgt = [e["n_target"] for e in ex]
    learned = sum(sum(1 for x in e["labels"] if x != IGNORE) for e in ex)
    q = statistics.quantiles(n, n=100)
    print(json.dumps({"rows": len(ex), "dropped_over_max_len": len(dropped), "max_len": a.max_len,
                      "tokens": sum(n), "mean": round(statistics.mean(n)), "p50": round(q[49]), "p95": round(q[94]),
                      "p99": round(q[98]), "max": max(n), "target_tokens": sum(tgt), "learned_tokens": learned,
                      "masked_target_tokens": sum(e["n_masked"] for e in ex)}, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
