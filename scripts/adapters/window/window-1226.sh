#!/bin/bash
# window-1226.sh preflight|start|watch|status|stop|ack-mia|dry-run: the 12-26 qwen4 LoRA window,
# run from lab2x1 (plan §11). Rollouts = vLLM bf16 TP=2 on lab2x1 GPU0+1, bound to 127.0.0.1;
# trainer = pp split over the Sparks (spark1 stage 0 + trainer, spark2 stage 1), each under
# gb10-watchdog. spark1 reaches vLLM and the adapter puller through an ssh -R tunnel from here.
# DRY=1 (or `dry-run`) swaps every GPU process for a CPU fake and uses separate dirs and ports.
# Remote scripts and check expressions are single-quoted on purpose: they expand on the far side.
# shellcheck disable=SC2016
set -uo pipefail

DRY=${DRY:-0}
S1=${S1:-192.168.1.168}
S2=${S2:-192.168.1.169}
LINK1=${LINK1:-10.77.0.1}
LINK2=${LINK2:-10.77.0.2}
KEY=${KEY:-$HOME/.ssh/headless_server}
HERE=$(cd "$(dirname "$0")/.." && pwd)
SELF=$HERE/window/$(basename "$0")
MODEL_S=${MODEL_S:-/home/dead/runs/qwen4-sparks/serve/bf16}
KEEP=${KEEP:-/data/runs/qwen4-pilot/solve-rate/summary.json}
MIN_KEPT=${MIN_KEPT:-40}
DASH=${DASH:-$HOME/Projects/hands-off/fleet/adapters-dash/configs/lab2x1-smoke.toml}
SPLIT=${SPLIT:-12}
MASTER_PORT=${MASTER_PORT:-29500}
MAX_STEPS=${MAX_STEPS:-300}
SAVE_STEPS=${SAVE_STEPS:-5}
NUM_GEN=${NUM_GEN:-8}
# 32 in flight kept vLLM at 5% KV while the trainer starved once most groups had no reward spread;
# staleness 4 halves the queued samples (spark1 headroom) that the larger supply would otherwise fill.
INFLIGHT=${INFLIGHT:-128}
MAX_STALENESS=${MAX_STALENESS:-4}
LINK_TIMEOUT_S=${LINK_TIMEOUT_S:-7200}
RESUME=${RESUME:-}
PYINC=/home/dead/.local/share/uv/python/cpython-3.12-linux-aarch64-gnu/include/python3.12
if [ "$DRY" = 1 ]; then
  RUN=${RUN:-/home/dead/runs/qwen4-dry}
  LRUN=${LRUN:-/data/runs/qwen4-dry}
  VLLM_PORT=${VLLM_PORT:-18800}
  PULL_PORT=${PULL_PORT:-18802}
  FWD_VLLM=${FWD_VLLM:-18810}
  FWD_PULL=${FWD_PULL:-18812}
  MIN_AVAIL_GIB=${MIN_AVAIL_GIB:-4}
  FLOOR_MIB=${FLOOR_MIB:-2048}
  BELOW_S1=${BELOW_S1:-768}
  BELOW_S2=${BELOW_S2:-2048}
  RAMP_MIB=${RAMP_MIB:-1536}
  VLLM_WAIT_S=${VLLM_WAIT_S:-30}
  WATCH_EVERY=${WATCH_EVERY:-3}
  HARD_STOP=${HARD_STOP:-$(date -d '+10 min' --iso-8601=seconds)}
else
  RUN=${RUN:-/home/dead/runs/qwen4-pilot}
  LRUN=${LRUN:-/data/runs/qwen4-pilot}
  VLLM_PORT=${VLLM_PORT:-8000}
  PULL_PORT=${PULL_PORT:-8002}
  FWD_VLLM=${FWD_VLLM:-18000}
  FWD_PULL=${FWD_PULL:-18002}
  MIN_AVAIL_GIB=${MIN_AVAIL_GIB:-100}
  FLOOR_MIB=${FLOOR_MIB:-10240}
  BELOW_S1=${BELOW_S1:-77824}
  BELOW_S2=${BELOW_S2:-69632}
  VLLM_WAIT_S=${VLLM_WAIT_S:-2400}
  WATCH_EVERY=${WATCH_EVERY:-30}
  HARD_STOP=${HARD_STOP:-2026-12-27T09:00:00+01:00}
fi
SSH=(ssh -i "$KEY" -o BatchMode=yes -o ConnectTimeout=10)
mkdir -p "$LRUN/pids" "$LRUN/logs"
WLOG=$LRUN/logs/window.log

log() { echo "$(date '+%F %T') $*" | tee -a "$WLOG" >&2; }
journal() {
  printf '{"ts":%s,"event":"%s","host":"lab2x1","dry":%s%s}\n' "$(date +%s)" "$1" "$DRY" "${2:-}" \
    >> "$LRUN/journal.jsonl"
}
# rsh HOST ARGS... < script: run a bash script on a Spark with ARGS as $1...
rsh() {
  local host=$1
  shift
  "${SSH[@]}" "dead@$host" "bash -s -- $(printf '%q ' "$@")"
}
gate() { rsh "$S1" "$RUN" "$@" <<< 'r=$1; shift; python3 -I "$r/code/adapters/gate.py" "$r/gate.jsonl" "$@"'; }
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2> /dev/null; }
# start a lab2x1 process in its own session; its pid is also its process group id.
lstart() {
  local name=$1
  shift
  setsid "$@" < /dev/null >> "$LRUN/logs/$name.log" 2>&1 &
  echo $! > "$LRUN/pids/$name.pid"
}
lstop() {
  local f=$LRUN/pids/$1.pid pid
  alive "$f" || {
    rm -f "$f"
    return 0
  }
  pid=$(cat "$f")
  kill -TERM -- "-$pid" 2> /dev/null
  for _ in $(seq 1 "${2:-30}"); do
    kill -0 "$pid" 2> /dev/null || break
    sleep 1
  done
  kill -KILL -- "-$pid" 2> /dev/null
  rm -f "$f"
}

# ---- preflight ----

spark_checks() {
  # $1 host, $2 RUN, $3 MODEL, $4 MIN_AVAIL_GIB, $5 DRY, $6 ports to be free, $7 link peer, $8 label
  rsh "$1" "$2" "$3" "$4" "$5" "$6" "$7" "$8" << 'EOF'
run=$1 model=$2 min_avail=$3 dry=$4 ports=$5 peer=$6 role=$7
say() { printf '%-5s %-6s %s\n' "$1" "$role" "$2"; }
avail=$(awk '/^MemAvailable:/{print int($2/1048576)}' /proc/meminfo)
mia=$(ss -ltn | grep -cE ':(8888|18091)\b')
apps=$(nvidia-smi --query-compute-apps=pid --format=csv,noheader 2>/dev/null | grep -c .)
if [ "$dry" = 1 ]; then
  say info "dry: Mia check not applied (listeners on 8888/18091: $mia, GPU processes: $apps, MemAvailable ${avail} GiB)"
elif [ "$mia" -eq 0 ] && [ "$apps" -eq 0 ]; then
  say ok "Mia stopped: nothing on 8888/18091, no GPU processes"
else
  say FAIL "Mia not stopped: $mia listener(s) on 8888/18091, $apps GPU process(es)"
fi
if [ "$avail" -ge "$min_avail" ]; then say ok "MemAvailable ${avail} GiB"; else say FAIL "MemAvailable ${avail} GiB, want >= ${min_avail}"; fi
mkdir -p "$run/logs" "$run/pids"
free=$(df --output=avail --block-size=1G "$run" | tail -1 | tr -d ' ')
if [ "$free" -ge 100 ]; then say ok "$run disk ${free}G free"; else say FAIL "$run disk ${free}G free, want 100G"; fi
if [ -x "$HOME/gb10-watchdog/gb10-watchdog" ]; then say ok "watchdog built"; else say FAIL "no ~/gb10-watchdog/gb10-watchdog"; fi
if [ -x "$HOME/envs/train/bin/python" ]; then say ok "train venv"; else say FAIL "no ~/envs/train"; fi
n=$(ls "$model"/model-*.safetensors 2>/dev/null | wc -l)
if [ "$n" -eq 33 ] && [ -f "$model/config.json" ]; then say ok "model $model (33 shards)"; else say FAIL "model $model: $n shards"; fi
for p in $ports; do
  if ss -ltn | grep -q ":$p\b"; then say FAIL "port $p in use"; else say ok "port $p free"; fi
done
for f in "$run"/pids/*.pid; do
  [ -e "$f" ] || continue
  if kill -0 "$(cat "$f")" 2>/dev/null; then say FAIL "left from a previous run: $f alive"; fi
done
if [ -n "$peer" ]; then
  if ping -c 2 -W 1 -q "$peer" >/dev/null; then say ok "CX7 link to $peer"; else say FAIL "CX7 link to $peer down"; fi
fi
EOF
}

preflight() {
  local bad=0 out
  say() {
    printf '%-5s %-6s %s\n' "$1" lab2x1 "$2"
    if [ "$1" = FAIL ]; then bad=1; fi
  }
  if [ "$DRY" = 1 ]; then
    say info "dry run: no GPU checks, fakes on ports $VLLM_PORT/$PULL_PORT/$FWD_VLLM/$FWD_PULL"
  else
    local ack=$LRUN/mia-stopped.ack
    if [ -f "$ack" ] && [ $(($(date +%s) - $(stat -c %Y "$ack"))) -lt 43200 ]; then
      say ok "Mia stop acknowledged: $(head -c 200 "$ack")"
    else
      say FAIL "no Mia stop ack from cc@dead in the last 12 h (window-1226.sh ack-mia 'dm #N')"
    fi
    local g used apps
    for g in 0 1; do
      used=$(nvidia-smi -i "$g" --query-gpu=memory.used --format=csv,noheader,nounits 2> /dev/null || echo 99999)
      apps=$(nvidia-smi -i "$g" --query-compute-apps=pid --format=csv,noheader 2> /dev/null | grep -c .)
      if [ "$apps" -eq 0 ] && [ "$used" -lt 1024 ]; then
        say ok "GPU $g free"
      else
        say FAIL "GPU $g busy: $used MiB, $apps process(es) (deepseek41 is cc@dead's to stop)"
      fi
    done
    if [ -f "$LRUN/serve/bf16/config.json" ]; then say ok "$LRUN/serve/bf16"; else say FAIL "no $LRUN/serve/bf16"; fi
    if [ -x /data/envs/vllm/bin/vllm ]; then say ok "vllm venv"; else say FAIL "no /data/envs/vllm"; fi
  fi
  local p
  for p in "$VLLM_PORT" "$PULL_PORT"; do
    if ss -ltn | grep -q ":$p\b"; then say FAIL "port $p in use"; else say ok "port $p free"; fi
  done
  local free
  free=$(df --output=avail --block-size=1G "$LRUN" | tail -1 | tr -d ' ')
  if [ "$free" -ge 50 ]; then say ok "$LRUN ${free}G free"; else say FAIL "$LRUN ${free}G free, want 50G"; fi
  for p in "$LRUN"/pids/*.pid; do
    [ -e "$p" ] || continue
    if alive "$p"; then say FAIL "left from a previous run: $p alive"; fi
  done
  local kept
  kept=$(python3 -I -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["kept_ids"]))' "$KEEP" 2> /dev/null || echo 0)
  if [ "$kept" -ge "$MIN_KEPT" ]; then say ok "solve-rate: $kept kept tasks ($KEEP)"; else say FAIL "solve-rate: $kept kept, want >= $MIN_KEPT ($KEEP)"; fi
  if out=$(
    python3 -I - "$DASH" "$RUN" "$DRY" << 'EOF'
import sys, tomllib
cfg = tomllib.load(open(sys.argv[1], "rb"))
run, dry = sys.argv[2], sys.argv[3] == "1"
missing = {"lab2x1", "spark1", "spark2"} - set(cfg.get("hosts", {}))
glob = cfg.get("sources", {}).get("train", {}).get("dir_glob", "")
if missing:
    sys.exit(f"hosts missing: {sorted(missing)}")
if not dry and not glob.startswith(run + "/"):
    sys.exit(f"train source {glob} is not under {run}")
print(f"{cfg['id']} {cfg['window_start']} .. {cfg['window_end']}")
EOF
  ); then say ok "dashboard config $out"; else say FAIL "dashboard config $DASH: $out"; fi
  out=$(spark_checks "$S1" "$RUN" "$MODEL_S" "$MIN_AVAIL_GIB" "$DRY" "$FWD_VLLM $FWD_PULL $MASTER_PORT 8300" "$LINK2" spark1 2>&1) ||
    out="FAIL  spark1 ssh: $out"
  echo "$out"
  if grep -q '^FAIL' <<< "$out"; then bad=1; fi
  out=$(spark_checks "$S2" "$RUN" "$MODEL_S" "$MIN_AVAIL_GIB" "$DRY" "" "$LINK1" spark2 2>&1) ||
    out="FAIL  spark2 ssh: $out"
  echo "$out"
  if grep -q '^FAIL' <<< "$out"; then bad=1; fi
  if [ "$DRY" = 1 ]; then
    # Fakes are not real models: the dry run only needs the checks that touch its own wiring.
    return 0
  fi
  return $bad
}

# ---- start ----

start() {
  log "preflight"
  if ! preflight | tee -a "$WLOG"; then
    log "preflight failed, nothing started"
    return 1
  fi
  journal start ",\"hard_stop\":\"$HARD_STOP\""
  local h
  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" "$MODEL_S" <<< 'mkdir -p "$1/code/adapters" "$1/logs" "$1/pids"; [ -e "$1/serve" ] || ln -s "$(dirname "$2")" "$1/serve"'
    rsync -a --delete --exclude __pycache__ -e "${SSH[*]}" "$HERE/" "dead@$h:$RUN/code/adapters/" || {
      log "code sync to $h failed"
      return 1
    }
  done
  rsync -a -e "${SSH[*]}" "$KEEP" "dead@$S1:$RUN/keep.json"
  gate start --budget-h 24

  if [ "$DRY" = 1 ]; then
    lstart vllm python3 -I "$HERE/window/dry_fakes.py" vllm --listen "127.0.0.1:$VLLM_PORT" --log "$LRUN/logs/fake-vllm.jsonl"
  else
    lstart vllm env RUN="$LRUN" ENVS=/data/envs GPU=0,1 TP=2 HOST=127.0.0.1 PORT="$VLLM_PORT" SYNC=lora \
      WINDOW=16384 MAX_INFLIGHT="$INFLIGHT" MAX_STALENESS="$MAX_STALENESS" "$HERE/window/vllm-serve.sh" B --gpu-memory-utilization 0.85
  fi
  log "vLLM pid $(cat "$LRUN/pids/vllm.pid"), waiting for /health (${VLLM_WAIT_S} s)"
  local t=0
  until curl -sf "http://127.0.0.1:$VLLM_PORT/health" > /dev/null; do
    if ! alive "$LRUN/pids/vllm.pid" || [ "$t" -ge "$VLLM_WAIT_S" ]; then
      gate vllm_up red --note "no /health after ${t} s, see lab2x1 $LRUN/logs/vllm.log"
      stop "vLLM did not come up"
      return 1
    fi
    sleep 5
    t=$((t + 5))
  done
  gate vllm_up green --note "lab2x1 GPU0+1 TP=2, up in ${t} s"

  lstart lora-sync python3 -I "$HERE/lora_sync.py" serve --listen "127.0.0.1:$PULL_PORT" \
    --source "dead@$S1" --ssh-key "$KEY" --prefix "$RUN"
  tunnel_up || {
    stop "tunnel to spark1 failed"
    return 1
  }

  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" <<< 'cd "$1" || exit 1; : > logs/mem.log; RUN=$1 setsid code/adapters/window/memguard.sh 0 < /dev/null > /dev/null 2>&1 & echo $! > "$1/pids/memguard.pid"'
  done

  local env_=(env RUN="$RUN" FLOOR_MIB="$FLOOR_MIB" ENVS=/home/dead/envs C_INCLUDE_PATH="$PYINC"
    HF_DEACTIVATE_ASYNC_LOAD=1 NCCL_SOCKET_IFNAME=enp1s0f0np0 PP_LINK_TIMEOUT_S="$LINK_TIMEOUT_S")
  local s2cmd s1cmd
  if [ "$DRY" = 1 ]; then
    s2cmd=(python3 -I code/adapters/window/dry_fakes.py stage --seconds 3600)
    s1cmd=(python3 -I code/adapters/window/dry_fakes.py trainer --out "$RUN/train-B-dry"
      --vllm "http://127.0.0.1:$FWD_VLLM" --pull "http://127.0.0.1:$FWD_PULL/pull"
      --sync-log "$RUN/sync.jsonl" --steps 3 --ramp-mib "$RAMP_MIB")
  else
    # Same allocator as train.sh gives stage 0: without expandable segments stage 1 fragments ~5 GiB.
    s2cmd=(env PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True
      /home/dead/envs/train/bin/python code/adapters/pp_stage.py --model "$RUN/serve/bf16"
      --split "$SPLIT" --master "$LINK1:$MASTER_PORT" --cuda-fraction 0.75)
    s1cmd=(env GPU=0 VLLM_URL="http://127.0.0.1:$FWD_VLLM" WORKLOAD=letichat
      code/adapters/window/train.sh B --pipeline-split "$SPLIT" --pipeline-master "$LINK1:$MASTER_PORT"
      --vllm-sync-pull "http://127.0.0.1:$FWD_PULL/pull" --sync-log "$RUN/sync.jsonl"
      --keep-ids "$RUN/keep.json" --num-generations "$NUM_GEN" --max-inflight "$INFLIGHT" --max-staleness "$MAX_STALENESS"
      --save-steps "$SAVE_STEPS" --max-steps "$MAX_STEPS")
    if [ -n "$RESUME" ]; then s1cmd+=(--resume-from-checkpoint "$RESUME"); fi
  fi
  rsh "$S2" "$RUN" "${env_[@]}" code/adapters/window/stage-run.sh stage1 "$BELOW_S2" -- "${s2cmd[@]}" \
    <<< 'set -m; cd "$1" || exit 1; shift; setsid "$@" < /dev/null >> logs/stage1.log 2>&1 &'
  rsh "$S1" "$RUN" "${env_[@]}" code/adapters/window/stage-run.sh trainer "$BELOW_S1" -- "${s1cmd[@]}" \
    <<< 'set -m; cd "$1" || exit 1; shift; setsid "$@" < /dev/null >> logs/trainer.log 2>&1 &'
  sleep 2
  log "stage 1 on spark2 and trainer on spark1 started under gb10-watchdog (logs $RUN/logs/{stage1,trainer}.log, $RUN/watchdog.log)"
  journal launched
  export DRY HARD_STOP
  lstart watch "$SELF" watch
  log "watch pid $(cat "$LRUN/pids/watch.pid"), hard stop $HARD_STOP"
}

tunnel_up() {
  lstop tunnel 5
  lstart tunnel "${SSH[@]}" -N -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=4 \
    -R "127.0.0.1:$FWD_VLLM:127.0.0.1:$VLLM_PORT" -R "127.0.0.1:$FWD_PULL:127.0.0.1:$PULL_PORT" "dead@$S1"
  local ok=""
  for _ in $(seq 1 10); do
    sleep 1
    if rsh "$S1" "$FWD_VLLM" "$FWD_PULL" <<< 'curl -sf http://127.0.0.1:$1/health >/dev/null && curl -sf http://127.0.0.1:$2/health >/dev/null'; then
      ok=1
      break
    fi
  done
  if [ -z "$ok" ]; then
    gate tunnel red --note "spark1 cannot reach vLLM/lora_sync through the -R tunnel, see $LRUN/logs/tunnel.log"
    return 1
  fi
  gate tunnel green --note "spark1 127.0.0.1:$FWD_VLLM -> vLLM, :$FWD_PULL -> lora_sync"
  log "tunnel up (pid $(cat "$LRUN/pids/tunnel.pid"))"
}

# ---- watch: stop rules ----

watch() {
  local hard fails=0 last_tunnel=0 rcs t_rc s_rc
  hard=$(date -d "$HARD_STOP" +%s)
  log "watch: every ${WATCH_EVERY} s, hard stop $HARD_STOP"
  while :; do
    sleep "$WATCH_EVERY"
    if [ "$(date +%s)" -ge "$hard" ]; then
      stop "hard stop $HARD_STOP"
      return
    fi
    rcs=$(rsh "$S1" "$RUN" <<< 'cat "$1/logs/trainer.rc" 2>/dev/null || echo -')
    t_rc=${rcs:--}
    rcs=$(rsh "$S2" "$RUN" <<< 'cat "$1/logs/stage1.rc" 2>/dev/null || echo -')
    s_rc=${rcs:--}
    case $t_rc in
      -) ;;
      0)
        gate trainer_exit green --value 0
        stop "trainer finished"
        return
        ;;
      99)
        stop "gb10-watchdog killed the trainer on spark1 (exit 99)"
        return
        ;;
      *)
        gate trainer_exit red --value "$t_rc"
        stop "trainer exited $t_rc"
        return
        ;;
    esac
    case $s_rc in
      -) ;;
      99)
        stop "gb10-watchdog killed stage 1 on spark2 (exit 99)"
        return
        ;;
      *)
        stop "stage 1 exited $s_rc"
        return
        ;;
    esac
    if curl -sf -m 10 "http://127.0.0.1:$VLLM_PORT/health" > /dev/null; then fails=0; else fails=$((fails + 1)); fi
    if [ "$fails" -ge 4 ]; then
      gate vllm_up red --note "vLLM /health failed 4 times in a row"
      stop "vLLM down"
      return
    fi
    if ! alive "$LRUN/pids/tunnel.pid" && [ $(($(date +%s) - last_tunnel)) -ge 300 ]; then
      last_tunnel=$(date +%s)
      log "tunnel died, restarting"
      tunnel_up || log "tunnel restart failed, the trainer's next sync will fail"
    fi
  done
}

# ---- stop: hand the boxes back ----

spark_stop() {
  # $1 host, $2 stage name, $3 seconds to wait after INT
  rsh "$1" "$RUN" "$2" "$3" << 'EOF'
run=$1 name=$2 wait_s=$3 f=$1/pids/$2.pid
if [ -f "$f" ] && kill -0 "$(cat "$f")" 2>/dev/null; then
  pid=$(cat "$f")
  kill -INT "$pid"
  for _ in $(seq 1 "$wait_s"); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
  if kill -0 "$pid" 2>/dev/null; then kill -TERM "$pid"; sleep 30; fi
  # stage-run.sh was started by setsid: everything it started shares its session.
  if kill -0 "$pid" 2>/dev/null; then pkill -KILL -s "$pid"; sleep 2; fi
fi
echo "$name rc $(cat "$run/logs/$name.rc" 2>/dev/null || echo none)"
EOF
}

stop() {
  local reason=${1:-manual}
  log "STOP: $reason"
  journal stop ",\"reason\":\"$reason\""
  if [ "${WATCHING:-0}" != 1 ] && alive "$LRUN/pids/watch.pid" && [ "$(cat "$LRUN/pids/watch.pid")" != "$$" ]; then
    lstop watch 2
  fi
  spark_stop "$S1" trainer "${STOP_WAIT_TRAINER:-180}" | tee -a "$WLOG"
  spark_stop "$S2" stage1 60 | tee -a "$WLOG"
  local h
  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" <<< 'f=$1/pids/memguard.pid; [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null; rm -f "$f"'
  done
  lstop tunnel 5
  lstop lora-sync 5
  if [ "${KEEP_VLLM:-0}" = 1 ]; then
    # The paired eval reads the last checkpoint off this server; a second stop hands the GPUs back.
    log "vLLM kept on GPU0+1 for the eval (pid $(cat "$LRUN/pids/vllm.pid" 2> /dev/null)); no handback yet"
    journal eval-hold
    rm -f "$LRUN/pids/watch.pid"
    return 0
  fi
  lstop vllm 90
  local hand=ok msg
  if [ "$DRY" != 1 ]; then
    # vLLM's workers release the GPUs seconds after the leader exits: judge only once they are gone.
    local g apps busy t=0 wait_s=${GPU_EXIT_WAIT_S:-120}
    while :; do
      busy=0
      for g in 0 1; do
        apps=$(nvidia-smi -i "$g" --query-compute-apps=pid --format=csv,noheader 2> /dev/null | grep -c .)
        if [ "$apps" -ne 0 ]; then busy=1; fi
      done
      if [ "$busy" = 0 ] || [ "$t" -ge "$wait_s" ]; then break; fi
      sleep 2
      t=$((t + 2))
    done
    for g in 0 1; do
      apps=$(nvidia-smi -i "$g" --query-compute-apps=pid --format=csv,noheader 2> /dev/null | grep -c .)
      if [ "$apps" -ne 0 ]; then hand=FAIL; fi
      log "lab2x1 GPU $g: $apps process(es) after ${t} s"
    done
  fi
  for h in "$S1" "$S2"; do
    msg=$(
      rsh "$h" "$RUN" << 'EOF'
left=0
for f in "$1"/pids/*.pid; do [ -e "$f" ] && kill -0 "$(cat "$f")" 2>/dev/null && left=$((left + 1)); done
echo "$(hostname) MemAvailable $(awk '/^MemAvailable:/{print int($2/1048576)}' /proc/meminfo) GiB, own processes left $left"
EOF
    )
    log "$msg"
    case $msg in *"left 0") ;; *) hand=FAIL ;; esac
  done
  if [ "$hand" = ok ]; then
    msg="HANDBACK: window stopped ($reason). Sparks and lab2x1 GPU0+1 free - cc@dead may restart Mia and deepseek41."
  else
    msg="HANDBACK BLOCKED: window stopped ($reason) but processes are left, see $WLOG"
  fi
  log "$msg"
  echo "$msg" > "$LRUN/handback.txt"
  journal handback ",\"state\":\"$hand\""
  rm -f "$LRUN/pids/watch.pid"
}

status() {
  local f
  for f in "$LRUN"/pids/*.pid; do
    [ -e "$f" ] || continue
    if alive "$f"; then echo "lab2x1 $(basename "$f" .pid) $(cat "$f") alive"; else echo "lab2x1 $(basename "$f" .pid) dead"; fi
  done
  if curl -sf -m 5 "http://127.0.0.1:$VLLM_PORT/health" > /dev/null; then echo "vLLM healthy"; else echo "vLLM not answering"; fi
  local h
  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" << 'EOF'
for f in "$1"/pids/*.pid; do
  [ -e "$f" ] || continue
  if kill -0 "$(cat "$f")" 2>/dev/null; then s=alive; else s=dead; fi
  echo "$(hostname) $(basename "$f" .pid) $s"
done
for f in "$1"/logs/*.rc; do [ -e "$f" ] && echo "$(hostname) $(basename "$f") $(cat "$f")"; done
echo "$(hostname) MemAvailable $(awk '/^MemAvailable:/{print int($2/1048576)}' /proc/meminfo) GiB"
t=$(ls -dt "$1"/train-B-* 2>/dev/null | head -1)
[ -n "$t" ] && tail -n 1 "$t/train.jsonl" 2>/dev/null | cut -c1-300
tail -n 2 "$1/watchdog.log" 2>/dev/null
EOF
  done
  [ -f "$LRUN/handback.txt" ] && cat "$LRUN/handback.txt"
  return 0
}

# ---- dry run: CPU fakes, both stop paths ----

dry_run() {
  if [ "$DRY" != 1 ]; then
    DRY=1 exec "$SELF" dry-run
  fi
  local pass=0 failn=0 ev=$LRUN/evidence
  check() {
    if eval "$2"; then
      echo "PASS $1"
      pass=$((pass + 1))
    else
      echo "FAIL $1"
      failn=$((failn + 1))
    fi
  }
  rm -rf "$ev" "$LRUN/handback.txt" "$LRUN/logs" && mkdir -p "$ev" "$LRUN/logs"
  rsh "$S1" "$RUN" <<< 'rm -rf "$1"'
  rsh "$S2" "$RUN" <<< 'rm -rf "$1"'
  rm -rf "$RUN"

  echo "== scenario 1: the fake trainer ramps host memory, gb10-watchdog kills it, the watch stops the window"
  RAMP_MIB=$RAMP_MIB start || return 1
  local t=0
  while alive "$LRUN/pids/watch.pid" && [ "$t" -lt 180 ]; do
    sleep 2
    t=$((t + 2))
  done
  mkdir -p "$ev/1"
  rsync -a -e "${SSH[*]}" "dead@$S1:$RUN/" "$ev/1/spark1/" --exclude code
  rsync -a -e "${SSH[*]}" "dead@$S2:$RUN/" "$ev/1/spark2/" --exclude code
  cp -a "$LRUN/logs" "$LRUN/handback.txt" "$LRUN/journal.jsonl" "$ev/1/"
  check "trainer exit 99" '[ "$(cat "$ev/1/spark1/logs/trainer.rc")" = 99 ]'
  check "watchdog.log has a KILL line on spark1" 'grep -q " KILL " "$ev/1/spark1/watchdog.log"'
  check "stage1 stopped by the window (not 99)" '[ -s "$ev/1/spark2/logs/stage1.rc" ] && [ "$(cat "$ev/1/spark2/logs/stage1.rc")" != 99 ]'
  check "3 adapters synced (sync.jsonl)" '[ "$(wc -l < "$ev/1/spark1/sync.jsonl")" -eq 3 ]'
  check "the fake vLLM found every adapter on lab2x1" '[ "$(grep -c "\"present_here\":true" "$ev/1/logs/fake-vllm.jsonl")" -eq 3 ]'
  check "gate.jsonl has watchdog_trainer red" 'grep -q "\"item\":\"watchdog_trainer\",\"state\":\"red\"" "$ev/1/spark1/gate.jsonl"'
  check "window log says watchdog killed the trainer" 'grep -q "STOP: gb10-watchdog killed the trainer" "$ev/1/logs/window.log"'
  check "handback ok" 'grep -q "^HANDBACK:" "$ev/1/handback.txt"'
  check "lab2x1 fakes gone" '! ss -ltn | grep -qE ":($VLLM_PORT|$PULL_PORT)\b"'

  echo "== scenario 2: manual stop while the fake trainer idles (SIGINT through stage-run and the watchdog)"
  rm -f "$LRUN/handback.txt"
  RAMP_MIB=0 start || return 1
  sleep 15
  stop "manual stop (dry run)"
  mkdir -p "$ev/2"
  rsync -a -e "${SSH[*]}" "dead@$S1:$RUN/" "$ev/2/spark1/" --exclude code
  rsync -a -e "${SSH[*]}" "dead@$S2:$RUN/" "$ev/2/spark2/" --exclude code
  cp -a "$LRUN/logs" "$LRUN/handback.txt" "$ev/2/"
  check "trainer stopped by SIGINT, not 99 (rc $(cat "$ev/2/spark1/logs/trainer.rc" 2> /dev/null))" '[ -s "$ev/2/spark1/logs/trainer.rc" ] && [ "$(cat "$ev/2/spark1/logs/trainer.rc")" != 99 ]'
  check "watch loop gone" '! alive "$LRUN/pids/watch.pid"'
  check "handback ok" 'grep -q "^HANDBACK:" "$ev/2/handback.txt"'
  echo "dry run: $pass passed, $failn failed; evidence in $ev"
  [ "$failn" -eq 0 ]
}

case ${1:-} in
  preflight) preflight ;;
  start) start ;;
  watch) WATCHING=1 watch ;;
  status) status ;;
  stop) stop "${2:-manual}" ;;
  ack-mia)
    echo "${2:?ack-mia 'what cc@dead said, e.g. dm #N 08:35 Mia stopped'} ($(date '+%F %T'))" > "$LRUN/mia-stopped.ack"
    journal mia-ack
    ;;
  dry-run) dry_run ;;
  *)
    echo "usage: window-1226.sh preflight|start|watch|status|stop [reason]|ack-mia TEXT|dry-run" >&2
    exit 2
    ;;
esac
