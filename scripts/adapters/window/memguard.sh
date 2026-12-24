#!/bin/bash
# memguard.sh [LIMIT_MIB]: host memory guard for a training box (GB10 memory is unified, so host memory
# is GPU memory). Every 5 s appends "<epoch> <MiB>" to $RUN/logs/mem.log, where MiB is
# MemTotal - MemAvailable: the figure the guard compares. Above the limit it stops the trainer and
# the pipeline stage first, then vLLM if the box is still over, before the kernel OOMs.
set -u
LIMIT_MIB=${1:-${LIMIT_MIB:-112640}}
RUN=${RUN:-$HOME/runs/qwen4-pilot}
log=$RUN/logs/mem.log
mkdir -p "$RUN/logs"
used_mib() {
  awk '/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} END{print int((t-a)/1024)}' /proc/meminfo
}
while :; do
  used=$(used_mib)
  echo "$(date +%s) $used" >>"$log"
  if [ "$used" -gt "$LIMIT_MIB" ]; then
    echo "$(date +%s) GUARD $used > $LIMIT_MIB, stopping the run" >>"$log"
    pkill -INT -u "$USER" -f 'trl_letibot[.]py'
    pkill -INT -u "$USER" -f 'pp_stage[.]py|pp_dry[.]py'
    pkill -u "$USER" -f 'logprob_gap[.]py'
    sleep 15
    if [ "$(used_mib)" -gt "$LIMIT_MIB" ]; then
      pkill -KILL -u "$USER" -f 'trl_letibot[.]py|pp_stage[.]py|pp_dry[.]py'
      pkill -u "$USER" -f 'vllm serve'
    fi
  fi
  sleep 5
done
