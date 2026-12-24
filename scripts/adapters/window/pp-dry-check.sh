#!/bin/bash
# pp-dry-check.sh: the layer-split dry check on the Spark pair (plan §11.6), run from lab2x1 once
# Mia is down. Stage 1 on spark2, stage 0 + LoRA on spark1, guards on both, gate lines on spark1.
set -uo pipefail
S1=${S1:-192.168.1.168}
S2=${S2:-192.168.1.169}
MASTER=${MASTER:-10.77.0.1:29500}
SPLIT=${SPLIT:-12}
TOKENS=${TOKENS:-8192}
STEPS=${STEPS:-3}
RUN=/home/dead/runs/qwen4-pilot
MODEL=${MODEL:-/home/dead/runs/qwen4-sparks/serve/bf16}
PYINC=/home/dead/.local/share/uv/python/cpython-3.12-linux-aarch64-gnu/include/python3.12
key=${KEY:-$HOME/.ssh/headless_server}
on() {
  local host=$1
  shift
  ssh -i "$key" -o BatchMode=yes "dead@$host" "$@"
}
env_="RUN=$RUN HF_DEACTIVATE_ASYNC_LOAD=1 C_INCLUDE_PATH=$PYINC NCCL_SOCKET_IFNAME=enp1s0f0np0 GLOO_SOCKET_IFNAME=enp1s0f0np0"
for h in "$S1" "$S2"; do
  on "$h" "cd $RUN && : >logs/mem.log && setsid -f env $env_ code/adapters/window/memguard.sh </dev/null >/dev/null 2>&1"
done
on "$S2" "cd $RUN && setsid -f env $env_ /home/dead/envs/train/bin/python code/adapters/pp_stage.py \
  --model $MODEL --split $SPLIT --master $MASTER </dev/null >logs/stage1.log 2>&1"
on "$S1" "cd $RUN && env $env_ /home/dead/envs/train/bin/python code/adapters/pp_dry.py --model $MODEL \
  --split $SPLIT --master $MASTER --tokens $TOKENS --steps $STEPS --work $RUN --gate $RUN/gate.jsonl \
  >logs/pp-dry.log 2>&1"
echo "stage 0 exit $?"
on "$S1" "grep '^{' $RUN/logs/pp-dry.log; tail -n 3 $RUN/logs/pp-dry.log | cut -c1-300"
peak2=$(on "$S2" "awk '\$2 ~ /^[0-9]+\$/ {if (\$2 > m) m = \$2} END {print m+0}' $RUN/logs/mem.log")
peak1=$(on "$S1" "awk '\$2 ~ /^[0-9]+\$/ {if (\$2 > m) m = \$2} END {print m+0}' $RUN/logs/mem.log")
state=green
if [ "$peak2" -ge 112640 ]; then state=red; fi
on "$S1" "python3 -I $RUN/code/adapters/gate.py $RUN/gate.jsonl pp_vram_stage1 $state --value $peak2 \
  --note 'spark2 host MiB peak, MemTotal-MemAvailable'"
echo "peak spark1 $peak1 MiB, spark2 $peak2 MiB"
on "$S2" "tail -n 3 $RUN/logs/stage1.log | cut -c1-300"
