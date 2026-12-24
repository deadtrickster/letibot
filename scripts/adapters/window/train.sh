#!/bin/bash
# train.sh A|B [trainer flags...]: the pilot's AsyncGRPO LoRA trainer on one GPU, against the
# rollout server vllm-serve.sh started. `train.sh B --max-steps 1` is the Sparks check's one step.
# WORKLOAD=letichat (default, plan §10) or letibot (the coding pilot, phase 2).
set -euo pipefail
variant=${1:?usage: train.sh A|B [flags]}
shift
RUN=${RUN:-/data/runs/qwen4-pilot}
ENVS=${ENVS:-/data/envs}
GPU=${GPU:-1}
WORKLOAD=${WORKLOAD:-letichat}
VLLM_URL=${VLLM_URL:-http://127.0.0.1:8000}
TASKS=${TASKS:-$HOME/letibot-build/adapters-tasks/tasks}
REPO=${REPO:-$HOME/Projects/letibot/letibot}
here=$(cd "$(dirname "$0")/.." && pwd)
if [ "$WORKLOAD" = letichat ]; then
  window=${WINDOW:-8192}
  work=(--workload letichat)
else
  window=${WINDOW:-65536}
  work=(--workload letibot --tasks-dir "$TASKS" --repo "$REPO" --work "$RUN/rollouts")
fi
case $variant in
  A) args=(--model "$RUN/serve/bf16" --load-in-4bit --window "$window") ;;
  B) args=(--model "$RUN/serve/bf16" --window "$window") ;;
  *)
    echo "variant is A or B" >&2
    exit 2
    ;;
esac
stamp=$(date -u +%Y%m%d-%H%M%S)
out=$RUN/train-$variant-$stamp
mkdir -p "$out" "$RUN/rollouts" "$RUN/records" "$RUN/logs"
printf '{"event":"train-start","variant":"%s","workload":"%s","out":"%s","ts":"%s"}\n' \
  "$variant" "$WORKLOAD" "$out" "$stamp" >>"$RUN/journal.jsonl"
export CUDA_VISIBLE_DEVICES=$GPU PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True
"$ENVS/train/bin/python" "$here/trl_letibot.py" "${args[@]}" "${work[@]}" --split train \
  --records "$RUN/records" --output-dir "$out" \
  --vllm-url "$VLLM_URL" "$@" 2>&1 | tee -a "$RUN/logs/train-$variant-$stamp.log"
