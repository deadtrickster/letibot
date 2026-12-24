#!/bin/bash
# preflight.sh: may the window start? The GPUs free, /data with room, the ports free, nothing of a
# previous run left. Prints one line per check; exit 1 when any fails.
set -uo pipefail
RUN=${RUN:-/data/runs/qwen4-pilot}
GPUS=${GPUS:-0 1}
PORTS=${PORTS:-8000 8300}
MIN_FREE_GB=${MIN_FREE_GB:-300}
bad=0
say() {
  printf '%-6s %s\n' "$1" "$2"
  if [ "$1" = FAIL ]; then bad=1; fi
}
for g in $GPUS; do
  used=$(nvidia-smi -i "$g" --query-gpu=memory.used --format=csv,noheader,nounits 2>/dev/null || echo "?")
  apps=$(nvidia-smi -i "$g" --query-compute-apps=pid --format=csv,noheader 2>/dev/null | wc -l)
  if [ "$apps" -eq 0 ] && [ "$used" != "?" ] && [ "$used" -lt 1024 ]; then
    say ok "GPU $g free (${used} MiB used)"
  else
    say FAIL "GPU $g busy: ${used} MiB used, $apps process(es)"
  fi
done
free=$(df --output=avail --block-size=1G /data | tail -1 | tr -d ' ')
if [ "$free" -ge "$MIN_FREE_GB" ]; then say ok "/data ${free}G free"; else say FAIL "/data ${free}G free, want ${MIN_FREE_GB}G"; fi
for p in $PORTS; do
  if ss -ltn "sport = :$p" | grep -q LISTEN; then say FAIL "port $p in use"; else say ok "port $p free"; fi
done
for proc in "vllm serve" trl_letibot.py; do
  if pgrep -u "$USER" -f -- "$proc" >/dev/null; then say FAIL "a $proc is still running"; else say ok "no $proc running"; fi
done
for d in "$RUN/serve/fp8" "$RUN/serve/bf16" /data/envs/vllm /data/envs/train; do
  if [ -e "$d" ]; then say ok "$d"; else say FAIL "$d missing"; fi
done
exit $bad
