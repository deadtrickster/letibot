#!/bin/bash
# sparks-check.sh: the install-and-run check on the Spark pair (plan §9.4, §10.5), run from lab2x1.
# spark1 serves bf16 Qwen4 (variant B, NCCL sync); spark2 trains one LoRA step on letichat rollouts,
# saves a checkpoint, then measures the logprob gap. Each item lands in spark2's RUN/gate.jsonl.
set -uo pipefail
S1=${S1:-192.168.1.168}
S2=${S2:-192.168.1.169}
LINK1=${LINK1:-10.77.0.1}
RUN=${RUN:-/home/dead/runs/qwen4-sparks}
BUDGET_H=${BUDGET_H:-4}
# B (bf16 server and trainer) does not fit one GB10: 124 of 126 GB at load, the box thrashed.
VARIANT=${VARIANT:-A}
quant=""
if [ "$VARIANT" = A ]; then quant=--load-in-4bit; fi
key=${KEY:-$HOME/.ssh/headless_server}
on() {
  local host=$1
  shift
  ssh -i "$key" -o BatchMode=yes "dead@$host" "$@"
}
# Triton compiles a C driver at first use and needs Python.h. The Sparks venvs sit on a system
# Python without headers, so the uv-managed headers of the same minor version are used.
PYINC=${PYINC:-/home/dead/.local/share/uv/python/cpython-3.12-linux-aarch64-gnu/include/python3.12}
env_=(RUN="$RUN" ENVS=/home/dead/envs C_INCLUDE_PATH="$PYINC")
gate() { on "$S2" "python3 -I $RUN/code/adapters/gate.py $RUN/gate.jsonl $*"; }

gate start --budget-h "$BUDGET_H"
# setsid -f: the server must outlive this ssh, and the ssh must return. A server already up is kept.
curl -sf "http://$S1:8000/health" >/dev/null ||
  on "$S1" "cd $RUN && setsid -f env ${env_[*]} GPU=0 HOST=0.0.0.0 SYNC=nccl WINDOW=8192 MAX_INFLIGHT=8 \
  code/adapters/window/vllm-serve.sh $VARIANT --gpu-memory-utilization ${VLLM_UTIL:-0.70} </dev/null >logs/vllm-serve.out 2>&1"
ready=""
for _ in $(seq 1 120); do
  if curl -sf "http://$S1:8000/health" >/dev/null; then
    ready=1
    break
  fi
  sleep 15
done
if [ -z "$ready" ]; then
  gate vllm_up red --note "'no /health in 30 min, see spark1 $RUN/logs/vllm-serve.out'"
  exit 1
fi
gate vllm_up green --note "'spark1 bf16, NCCL sync'"

on "$S2" "cd $RUN && env ${env_[*]} GPU=0 VLLM_URL=http://$LINK1:8000 NCCL_SOCKET_IFNAME=enp1s0f0np0 \
  code/adapters/window/train.sh $VARIANT --max-steps 1 --save-steps 1 --num-generations 4 \
  --gradient-accumulation-steps 1 --max-inflight 8 --ngram-device gpu >logs/train-check.out 2>&1"
rc=$?
out=$(on "$S2" "ls -dt $RUN/train-$VARIANT-* | head -1")
steps=$(on "$S2" "grep -c '\"loss\"' $out/train.jsonl 2>/dev/null || echo 0")
ckpt=$(on "$S2" "ls -d $out/checkpoint-* 2>/dev/null | head -1")
groups=$(on "$S2" "wc -l <$out/rollouts.jsonl 2>/dev/null || echo 0")
if [ "$rc" -eq 0 ] && [ "$steps" -ge 1 ]; then gate lora_step green --value "$steps"; else gate lora_step red --value "$steps" --note "'exit $rc'"; fi
if [ -n "$ckpt" ]; then gate checkpoint green --note "'$ckpt'"; else gate checkpoint red; fi
if [ "$groups" -ge 4 ]; then gate rollout_group green --value "$groups"; else gate rollout_group red --value "$groups"; fi

on "$S2" "cd $RUN && /home/dead/envs/train/bin/python code/adapters/logprob_gap.py --model $RUN/serve/bf16 $quant --ngram-device gpu \
  --records $RUN/records --temperature 0.8 --max-calls 16 --out $RUN/gap.jsonl >logs/gap.out 2>&1"
gap=$(on "$S2" "tail -n 1 $RUN/gap.jsonl 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)[\"mean_abs\"])' 2>/dev/null")
if [ -n "$gap" ]; then
  if python3 -c "import sys; sys.exit(0 if float('$gap') <= 0.1 else 1)"; then gate logprob_gap green --value "$gap"; else gate logprob_gap red --value "$gap"; fi
else
  gate logprob_gap red --note "'no gap measured, see spark2 $RUN/logs/gap.out'"
fi
on "$S1" "pkill -u dead -f 'vllm serve' || true"
