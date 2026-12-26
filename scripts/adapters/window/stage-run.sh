#!/bin/bash
# stage-run.sh NAME BELOW_START_MIB -- CMD...: run one training process on a Spark under
# gb10-watchdog in exec mode, so the floor is measured before CMD allocates anything.
# Writes $RUN/pids/NAME.pid (this wrapper; INT/TERM are forwarded to the watchdog, which forwards
# them to CMD's process group) and $RUN/logs/NAME.rc (CMD's exit, 99 = the watchdog killed it).
set -uo pipefail
name=${1:?usage: stage-run.sh NAME BELOW_START_MIB -- CMD...}
below=${2:?usage: stage-run.sh NAME BELOW_START_MIB -- CMD...}
shift 2
if [ "${1:-}" != "--" ]; then
  echo "usage: stage-run.sh NAME BELOW_START_MIB -- CMD..." >&2
  exit 2
fi
shift
RUN=${RUN:?RUN is the run dir}
WATCHDOG=${WATCHDOG:-$HOME/gb10-watchdog/gb10-watchdog}
FLOOR_MIB=${FLOOR_MIB:-10240}
RATE_MIB_S=${RATE_MIB_S:-4096}
# A weight load reads ~34 GB/s for ~2 s; a 1 s horizon projects that burst past the floor.
HORIZON_MS=${HORIZON_MS:-100}
mkdir -p "$RUN/pids" "$RUN/logs"
rm -f "$RUN/logs/$name.rc"
echo $$ > "$RUN/pids/$name.pid"
journal() {
  printf '{"ts":%s,"event":"%s","stage":"%s","host":"%s"%s}\n' \
    "$(date +%s)" "$1" "$name" "$(hostname)" "${2:-}" >> "$RUN/journal.jsonl"
}

# Job control: without it a background job starts with SIGINT ignored, and the trainer would inherit
# that through the watchdog's exec and never see the stop's SIGINT.
set -m
"$WATCHDOG" --floor-mib "$FLOOR_MIB" --below-start-mib "$below" --rate-mib-s "$RATE_MIB_S" --horizon-ms "$HORIZON_MS" \
  --log "$RUN/watchdog.log" -- "$@" &
wd=$!
echo "$wd" > "$RUN/pids/$name.watchdog.pid"
journal stage-start ",\"watchdog_pid\":$wd,\"below_start_mib\":$below,\"floor_mib\":$FLOOR_MIB"
# shellcheck disable=SC2329 # called from the traps below
forward() { kill -s "$1" "$wd" 2> /dev/null; }
trap 'forward INT' INT
trap 'forward TERM' TERM
trap 'forward HUP' HUP

# A trapped signal interrupts wait with a status > 128; wait again until the watchdog itself exits.
while :; do
  wait "$wd"
  rc=$?
  if [ "$rc" -gt 128 ] && kill -0 "$wd" 2> /dev/null; then continue; fi
  break
done
echo "$rc" > "$RUN/logs/$name.rc"
journal stage-exit ",\"rc\":$rc"
if [ "$rc" -eq 99 ]; then
  python3 -I "$RUN/code/adapters/gate.py" "$RUN/gate.jsonl" "watchdog_$name" red \
    --note "gb10-watchdog killed $name on $(hostname), see $RUN/watchdog.log" || true
fi
rm -f "$RUN/pids/$name.pid" "$RUN/pids/$name.watchdog.pid"
exit "$rc"
