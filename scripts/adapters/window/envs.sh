#!/bin/bash
# envs.sh [vllm|train|all]: the two pilot venvs under /data/envs, at the recipe's pins, checked
# with no GPU. Run before a window opens; a window never waits on a download.
set -euo pipefail
ENVS=${ENVS:-/data/envs}
# The recipe's HF Jobs pins (trl-recipes harness-adapters/Qwen4-35B-A3B/recipe.yaml): the vLLM
# nightly that serves Qwen4Exp with runtime LoRA, TRL at huggingface/trl#8604's head (Qwen4 tree
# packing), transformers main for the trainer.
VLLM_COMMIT=${VLLM_COMMIT:-46e324e5827bcdabe84275a6caef070ba1be84ad}
VLLM_TRANSFORMERS=${VLLM_TRANSFORMERS:-5.24.1}
TRL_REF=${TRL_REF:-f749d9b7c31dad7254d8da1c2f7f0eed72625cc7}
TRANSFORMERS_COMMIT=${TRANSFORMERS_COMMIT:-58ce8a787d82f3713681921ccd7af29cf2c1d038}
UV=${UV:-$HOME/.local/bin/uv}
what=${1:-all}

vllm_env() {
  "$UV" venv -q --allow-existing --python-preference only-managed --python 3.12 "$ENVS/vllm"
  "$UV" pip install -q --python "$ENVS/vllm/bin/python" --torch-backend auto \
    --extra-index-url "https://wheels.vllm.ai/$VLLM_COMMIT" vllm "transformers==$VLLM_TRANSFORMERS"
  CUDA_VISIBLE_DEVICES='' "$ENVS/vllm/bin/python" -c 'import vllm, transformers; print("vllm", vllm.__version__, "transformers", transformers.__version__)'
}

train_env() {
  local work
  work=$(mktemp -d)
  trap 'rm -rf "$work"' RETURN
  git init -q "$work/trl"
  git -C "$work/trl" fetch -q --depth 1 https://github.com/huggingface/trl "$TRL_REF"
  git -C "$work/trl" checkout -q FETCH_HEAD
  "$UV" build -q --wheel --out-dir "$work/dist" "$work/trl"
  "$UV" venv -q --allow-existing --python-preference only-managed --python 3.12 "$ENVS/train"
  "$UV" pip install -q --python "$ENVS/train/bin/python" --torch-backend auto \
    torch "transformers @ git+https://github.com/huggingface/transformers@$TRANSFORMERS_COMMIT" \
    "$work"/dist/trl-*.whl "peft>=0.22" "bitsandbytes>=0.51" accelerate datasets kernels "triton==3.7.1"
  mkdir -p "$ENVS/wheels"
  cp "$work"/dist/trl-*.whl "$ENVS/wheels/"
  CUDA_VISIBLE_DEVICES='' "$ENVS/train/bin/python" -c '
import torch, transformers, trl, peft, bitsandbytes
from transformers import Qwen4ExpForConditionalGeneration
from trl import AsyncGRPOTrainer
print("torch", torch.__version__, "transformers", transformers.__version__, "trl", trl.__version__, "peft", peft.__version__)'
}

mkdir -p "$ENVS"
case $what in
  vllm) vllm_env ;;
  train) train_env ;;
  all)
    vllm_env
    train_env
    ;;
  *)
    echo "usage: envs.sh [vllm|train|all]" >&2
    exit 2
    ;;
esac
