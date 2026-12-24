#!/bin/bash
# memguard.sh [LIMIT_MIB]: host memory record for a training box (GB10 memory is unified, so host
# memory is GPU memory). Every second appends "<epoch> <MiB>" to $RUN/logs/mem.log, MiB being
# MemTotal - MemAvailable. The cap itself is the kernel's: every stage runs in a cgroup with
# MemoryMax (see pp-dry-check.sh). A LIMIT_MIB > 0 adds the old userspace stop as a last resort.
set -u
LIMIT_MIB=${1:-${LIMIT_MIB:-0}}
RUN=${RUN:-$HOME/runs/qwen4-pilot}
log=$RUN/logs/mem.log
mkdir -p "$RUN/logs"
used_mib() {
  awk '/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} END{print int((t-a)/1024)}' /proc/meminfo
}
while :; do
  used=$(used_mib)
  echo "$(date +%s) $used" >>"$log"
  if [ "$LIMIT_MIB" -gt 0 ] && [ "$used" -gt "$LIMIT_MIB" ]; then
    echo "$(date +%s) GUARD $used > $LIMIT_MIB, stopping the run" >>"$log"
    pkill -KILL -u "$USER" -f 'trl_letibot[.]py|pp_stage[.]py|pp_dry[.]py'
  fi
  sleep 1
done
