#!/bin/bash
# pp-dry-check.sh: the layer-split dry check on the Spark pair (plan §11.6), run from lab2x1 once
# Mia is down. Every stage runs under a kernel memory cap (cgroup MemoryMax, no swap, OOM score
# raised so the kernel kills it rather than the box thrashing), plus PyTorch's CUDA fraction.
# Step 0 probes whether GB10 CUDA memory is charged to the cgroup at all.
set -uo pipefail
S1=${S1:-192.168.1.168}
S2=${S2:-192.168.1.169}
MASTER=${MASTER:-10.77.0.1:29500}
SPLIT=${SPLIT:-12}
TOKENS=${TOKENS:-2048,4096,8192}
STEPS=${STEPS:-2}
CAP=${CAP:-100G}
FRACTION=${FRACTION:-0.80}
RUN=/home/dead/runs/qwen4-pilot
MODEL=${MODEL:-/home/dead/runs/qwen4-sparks/serve/bf16}
PY=/home/dead/envs/train/bin/python
PYINC=/home/dead/.local/share/uv/python/cpython-3.12-linux-aarch64-gnu/include/python3.12
key=${KEY:-$HOME/.ssh/headless_server}
on() {
  local host=$1
  shift
  ssh -i "$key" -o BatchMode=yes "dead@$host" "export XDG_RUNTIME_DIR=/run/user/\$(id -u); $*"
}
env_="RUN=$RUN HF_DEACTIVATE_ASYNC_LOAD=1 C_INCLUDE_PATH=$PYINC NCCL_SOCKET_IFNAME=enp1s0f0np0"
capped() {
  echo "systemd-run --user --scope -p MemoryMax=$1 -p MemorySwapMax=0 --quiet -- choom -n 1000 --"
}
gate() { on "$S1" "python3 -I $RUN/code/adapters/gate.py $RUN/gate.jsonl $*"; }

# 0. does the cgroup see CUDA memory? 4G cap, 8 x 1 GiB CUDA tensors.
probe=$(on "$S1" "cd $RUN && $(capped 4G) $PY code/adapters/gpu_cgroup_probe.py 8 2>&1 | tail -n 1; echo rc=\$?")
echo "probe: $probe"
# A hard gate: real stages run only where the cap sees GPU memory. PROBE_ONLY=1 stops here anyway.
if echo "$probe" | grep -q survived; then
  gate gpu_cgroup red --note "'CUDA memory is not charged to the cgroup: the window ends here'"
  exit 3
fi
if ! echo "$probe" | grep -q "allocated"; then
  gate gpu_cgroup red --note "'the probe did not allocate at all: $probe'"
  exit 4
fi
gate gpu_cgroup green --note "'a 4G cap killed an 8 GiB CUDA allocation: the cgroup fences GPU memory'"
if [ "${PROBE_ONLY:-0}" = 1 ]; then
  exit 0
fi

for h in "$S1" "$S2"; do
  on "$h" "cd $RUN && : >logs/mem.log && setsid -f env $env_ code/adapters/window/memguard.sh </dev/null >/dev/null 2>&1"
done
on "$S2" "cd $RUN && setsid -f env $env_ $(capped "$CAP") $PY code/adapters/pp_stage.py --model $MODEL \
  --split $SPLIT --master $MASTER --cuda-fraction $FRACTION </dev/null >logs/stage1.log 2>&1"
on "$S1" "cd $RUN && env $env_ $(capped "$CAP") $PY code/adapters/pp_dry.py --model $MODEL --split $SPLIT \
  --master $MASTER --tokens $TOKENS --steps $STEPS --cuda-fraction $FRACTION --work $RUN --gate $RUN/gate.jsonl \
  >logs/pp-dry.log 2>&1"
echo "stage 0 exit $?"
on "$S1" "grep '^{' $RUN/logs/pp-dry.log; tail -n 3 $RUN/logs/pp-dry.log | cut -c1-300"
for h in "$S1" "$S2"; do
  peak=$(on "$h" "awk '\$2 ~ /^[0-9]+\$/ {if (\$2 > m) m = \$2} END {print m+0}' $RUN/logs/mem.log")
  echo "peak $h $peak MiB"
done
on "$S2" "pkill -INT -u dead -f 'python.*pp_stage[.]py'; tail -n 3 $RUN/logs/stage1.log | cut -c1-300"
for h in "$S1" "$S2"; do
  on "$h" "pkill -u dead -f 'bash .*window/memguard[.]sh'; free -m | sed -n 2p"
done
