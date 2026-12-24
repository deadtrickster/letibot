#!/bin/bash
# train.sh A|B [trainer flags...]: the pilot's AsyncGRPO LoRA trainer on one GPU, against the
# rollout server vllm-serve.sh started. `train.sh A --max-steps 3` is the smoke's three steps.
set -euo pipefail
variant=${1:?usage: train.sh A|B [flags]}
shift
RUN=${RUN:-/data/runs/qwen4-pilot}
ENVS=${ENVS:-/data/envs}
GPU=${GPU:-1}
TASKS=${TASKS:-$HOME/letibot-build/adapters-tasks/tasks}
REPO=${REPO:-$HOME/Projects/letibot/letibot}
here=$(cd "$(dirname "$0")/.." && pwd)
case $variant in
  A) args=(--model "$RUN/serve/bf16" --load-in-4bit --window "${WINDOW:-65536}") ;;
  B) args=(--model "$RUN/serve/bf16" --window "${WINDOW:-16384}") ;;
  *)
    echo "variant is A or B" >&2
    exit 2
    ;;
esac
stamp=$(date -u +%Y%m%d-%H%M%S)
out=$RUN/train-$variant-$stamp
mkdir -p "$out" "$RUN/rollouts" "$RUN/records" "$RUN/logs"
printf '{"event":"train-start","variant":"%s","out":"%s","ts":"%s"}\n' "$variant" "$out" "$stamp" >>"$RUN/journal.jsonl"
export CUDA_VISIBLE_DEVICES=$GPU PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True
"$ENVS/train/bin/python" "$here/trl_letibot.py" "${args[@]}" \
  --tasks-dir "$TASKS" --split train --repo "$REPO" \
  --work "$RUN/rollouts" --records "$RUN/records" --output-dir "$out" \
  --vllm-url http://127.0.0.1:8000 "$@" 2>&1 | tee -a "$RUN/logs/train-$variant-$stamp.log"
