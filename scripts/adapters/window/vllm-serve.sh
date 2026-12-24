#!/bin/bash
# vllm-serve.sh A|B: the pilot's rollout server on one GPU (plan §4.3.1), runtime LoRA on the
# full-attention q/k/v/o projections. A = FP8 weights, 64k window (the harness prompt alone is
# ~30k tokens). B = bf16 text-only, 16k unless WINDOW says more.
set -euo pipefail
variant=${1:?usage: vllm-serve.sh A|B}
RUN=${RUN:-/data/runs/qwen4-pilot}
ENVS=${ENVS:-/data/envs}
GPU=${GPU:-0}
PORT=${PORT:-8000}
MAX_STALENESS=${MAX_STALENESS:-8}
MAX_INFLIGHT=${MAX_INFLIGHT:-16}
HOST=${HOST:-127.0.0.1}
# GPU="0,1" with TP=2 spreads one server over both 96 GB cards.
TP=${TP:-1}
# lora: the trainer publishes adapter files vLLM loads (one box, or a shared filesystem).
# nccl: merged weights over NCCL, for a trainer on another box with no shared filesystem (Sparks).
SYNC=${SYNC:-lora}
case $variant in
  A)
    model=$RUN/serve/fp8
    window=${WINDOW:-65536}
    ;;
  B)
    model=$RUN/serve/bf16
    window=${WINDOW:-16384}
    ;;
  *)
    echo "variant is A or B" >&2
    exit 2
    ;;
esac
case $SYNC in
  lora)
    sync=(--enable-lora --max-lora-rank 32 --max-loras $((MAX_STALENESS + 2))
      --lora-target-modules q_proj k_proj v_proj o_proj)
    export VLLM_ALLOW_RUNTIME_LORA_UPDATING=1
    ;;
  nccl) sync=(--weight-transfer-config '{"backend":"nccl"}') ;;
  *)
    echo "SYNC is lora or nccl" >&2
    exit 2
    ;;
esac
mkdir -p "$RUN/logs"
export CUDA_VISIBLE_DEVICES=$GPU VLLM_SERVER_DEV_MODE=1
exec "$ENVS/vllm/bin/vllm" serve "$model" \
  --served-model-name qwen4-rollout \
  --host "$HOST" --port "$PORT" \
  --tensor-parallel-size "$TP" \
  --language-model-only \
  --max-model-len "$window" \
  --max-num-seqs $((2 * MAX_INFLIGHT)) \
  --enable-prefix-caching \
  --enable-auto-tool-choice --tool-call-parser qwen3_xml --reasoning-parser qwen3 \
  --default-chat-template-kwargs '{"enable_thinking": false}' \
  --return-tokens-as-token-ids --logprobs-mode processed_logprobs \
  "${sync[@]}" \
  "${@:2}" 2>&1 | tee -a "$RUN/logs/vllm-$variant.log"
