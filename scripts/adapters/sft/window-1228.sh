#!/bin/bash
# window-1228.sh preflight|start|watch|status|stop|ack-mia|dry-run|projection: the 12-28 tool-use
# LoRA SFT window (plan §18), run from lab2x1. The 12-26 layer split: spark1 = stage 0 + the SFT
# trainer, spark2 = stage 1 (pp_stage.py), each under gb10-watchdog through stage-run.sh. No rollout
# server: lab2x1 and DeepSeek are untouched.
# The split code (pp_stage.py, stage-run.sh, gate.py) is the 12-26 window's, from $ADAPTERS; the SFT
# code is this folder. Both are copied to the Sparks at start, and their commits go in the journal.
# Remote scripts are single-quoted on purpose: they expand on the far side.
# shellcheck disable=SC2016
set -uo pipefail

S1=${S1:-192.168.1.168}
S2=${S2:-192.168.1.169}
LINK1=${LINK1:-10.77.0.1}
LINK2=${LINK2:-10.77.0.2}
KEY=${KEY:-$HOME/.ssh/headless_server}
SFT=$(cd "$(dirname "$0")" && pwd)
SELF=$SFT/$(basename "$0")
ADAPTERS=${ADAPTERS:-/home/dead/letibot-build/wt-window-1226/scripts/adapters}
DATA=${DATA:-/home/dead/letibot-build/lora-candidates}
TRAIN=${TRAIN:-$DATA/tool-use-2026-12-25.v2.train.jsonl}
HELDOUT=${HELDOUT:-$DATA/tool-use-2026-12-25.v2.heldout.jsonl}
SCHEMAS=${SCHEMAS:-$DATA/tool-schemas-b1342da0b.json}
SPLIT_MANIFEST=${SPLIT_MANIFEST:-$DATA/tool-use-2026-12-25.v2.split.json}
MODEL_S=${MODEL_S:-/home/dead/runs/qwen4-sparks/serve/bf16}
SPLIT=${SPLIT:-12}
MASTER_PORT=${MASTER_PORT:-29500}
EPOCHS=${EPOCHS:-2}
GRAD_ACCUM=${GRAD_ACCUM:-16}
LR=${LR:-1e-4}
MAX_LEN=${MAX_LEN:-2048}
SAVE_STEPS=${SAVE_STEPS:-50}
S0_FRACTION=${S0_FRACTION:-0.80}
S1_FRACTION=${S1_FRACTION:-0.75}
FLOOR_MIB=${FLOOR_MIB:-10240}
BELOW_S1=${BELOW_S1:-77824}
BELOW_S2=${BELOW_S2:-69632}
MIN_AVAIL_GIB=${MIN_AVAIL_GIB:-100}
WATCH_EVERY=${WATCH_EVERY:-30}
STOP_WAIT_TRAINER=${STOP_WAIT_TRAINER:-420}
RESUME=${RESUME:-}
PYINC=/home/dead/.local/share/uv/python/cpython-3.12-linux-aarch64-gnu/include/python3.12
if [ "${DRY:-0}" = 1 ]; then
  RUN=${RUN:-/home/dead/runs/qwen4-sft-dry}
  LRUN=${LRUN:-/data/runs/qwen4-sft-dry}
  MAX_STEPS=${MAX_STEPS:-10}
  SAVE_STEPS=${DRY_SAVE_STEPS:-10}
  TF_EVAL=${TF_EVAL:-before}
  TF_LIMIT=${TF_LIMIT:-24}
  HARD_STOP=${HARD_STOP:-$(date -d '+75 min' --iso-8601=seconds)}
else
  RUN=${RUN:-/home/dead/runs/qwen4-sft-1228}
  LRUN=${LRUN:-/data/runs/qwen4-sft-1228}
  MAX_STEPS=${MAX_STEPS:--1}
  TF_EVAL=${TF_EVAL:-before,after}
  TF_LIMIT=${TF_LIMIT:-0}
  HARD_STOP=${HARD_STOP:-2026-12-28T06:00:00+01:00}
fi
# The trainer saves and stops on its own this long before the hard stop.
DEADLINE=${DEADLINE:-$(date -d "$HARD_STOP - ${TRAINER_MARGIN_MIN:-10} min" --iso-8601=seconds)}
SSH=(ssh -i "$KEY" -o BatchMode=yes -o ConnectTimeout=10)
mkdir -p "$LRUN/logs"
WLOG=$LRUN/logs/window.log

log() { echo "$(date '+%F %T') $*" | tee -a "$WLOG" >&2; }
journal() {
  printf '{"ts":%s,"event":"%s","host":"lab2x1","dry":%s%s}\n' "$(date +%s)" "$1" "${DRY:-0}" "${2:-}" \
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
commit_of() { git -C "$1" rev-parse --short HEAD 2> /dev/null || echo none; }
dirty_of() { if [ -n "$(git -C "$1" status --porcelain -- . 2> /dev/null)" ]; then echo dirty; else echo clean; fi; }

# ---- preflight ----

spark_checks() {
  # $1 host, $2 RUN, $3 MODEL, $4 MIN_AVAIL_GIB, $5 ports to be free, $6 link peer, $7 label
  rsh "$1" "$2" "$3" "$4" "$5" "$6" "$7" << 'EOF'
run=$1 model=$2 min_avail=$3 ports=$4 peer=$5 role=$6
say() { printf '%-5s %-6s %s\n' "$1" "$role" "$2"; }
avail=$(awk '/^MemAvailable:/{print int($2/1048576)}' /proc/meminfo)
mia=$(ss -ltn | grep -cE ':(8888|18091)\b')
apps=$(nvidia-smi --query-compute-apps=pid --format=csv,noheader 2>/dev/null | grep -c .)
if [ "$mia" -eq 0 ] && [ "$apps" -eq 0 ]; then
  say ok "Mia stopped: nothing on 8888/18091, no GPU processes"
else
  say FAIL "Mia not stopped: $mia listener(s) on 8888/18091, $apps GPU process(es)"
fi
if [ "$avail" -ge "$min_avail" ]; then say ok "MemAvailable ${avail} GiB"; else say FAIL "MemAvailable ${avail} GiB, want >= ${min_avail}"; fi
mkdir -p "$run/logs" "$run/pids"
free=$(df --output=avail --block-size=1G "$run" | tail -1 | tr -d ' ')
if [ "$free" -ge 50 ]; then say ok "$run disk ${free}G free"; else say FAIL "$run disk ${free}G free, want 50G"; fi
if [ -x "$HOME/gb10-watchdog/gb10-watchdog" ]; then say ok "watchdog built"; else say FAIL "no ~/gb10-watchdog/gb10-watchdog"; fi
if [ -x "$HOME/envs/train/bin/python" ]; then say ok "train venv"; else say FAIL "no ~/envs/train"; fi
n=$(find "$model" -maxdepth 1 -name 'model-*.safetensors' | wc -l)
if [ "$n" -ge 33 ] && [ -f "$model/config.json" ] && [ -f "$model/tokenizer.json" ]; then
  say ok "model $model ($n shards, tokenizer)"
else
  say FAIL "model $model: $n shards"
fi
for p in $ports; do
  if ss -ltn | grep -q ":$p\b"; then say FAIL "port $p in use"; else say ok "port $p free"; fi
done
for f in "$run"/pids/*.pid; do
  [ -e "$f" ] || continue
  if kill -0 "$(cat "$f")" 2>/dev/null; then say FAIL "left from a previous run: $f alive"; fi
done
if pgrep -u "$USER" -f 'trl_letibot[.]py|pp_stage[.]py|sft_tooluse[.]py' >/dev/null; then
  say FAIL "a trainer or stage process is running"
else
  say ok "no trainer or stage process"
fi
if ping -c 2 -W 1 -q "$peer" >/dev/null; then say ok "CX7 link to $peer"; else say FAIL "CX7 link to $peer down"; fi
EOF
}

preflight() {
  local bad=0 out f
  say() {
    printf '%-5s %-6s %s\n' "$1" lab2x1 "$2"
    if [ "$1" = FAIL ]; then bad=1; fi
  }
  local ack=$LRUN/mia-stopped.ack
  if [ -f "$ack" ] && [ $(($(date +%s) - $(stat -c %Y "$ack"))) -lt 43200 ]; then
    say ok "Mia stop acknowledged: $(head -c 200 "$ack")"
  else
    say FAIL "no Mia stop ack from cc@dead in the last 12 h ($(basename "$0") ack-mia 'dm #N ...')"
  fi
  for f in "$TRAIN" "$HELDOUT" "$SCHEMAS" "$SPLIT_MANIFEST" "$ADAPTERS/pp_stage.py" "$ADAPTERS/window/stage-run.sh" \
    "$ADAPTERS/gate.py"; do
    if [ -s "$f" ]; then say ok "$f"; else say FAIL "missing $f"; fi
  done
  if out=$(
    python3 -I - "$SPLIT_MANIFEST" "$TRAIN" "$HELDOUT" << 'EOF'
import hashlib, json, sys
m = json.load(open(sys.argv[1]))
for side, path in (("train", sys.argv[2]), ("heldout", sys.argv[3])):
    h = hashlib.sha256(open(path, "rb").read()).hexdigest()
    if h != m[side]["sha256"]:
        sys.exit(f"{side} sha256 {h[:12]} is not the manifest's {m[side]['sha256'][:12]}")
print(f"train {m['train']['rows']} rows, heldout {m['heldout']['rows']} rows, hashes match")
EOF
  ); then say ok "split: $out"; else say FAIL "split: $out"; fi
  say info "split code $ADAPTERS at $(commit_of "$ADAPTERS") ($(dirty_of "$ADAPTERS")), sft code at $(commit_of "$SFT") ($(dirty_of "$SFT"))"
  for f in "$LRUN"/pids/*.pid; do
    [ -e "$f" ] || continue
    if alive "$f"; then say FAIL "left from a previous run: $f alive"; fi
  done
  out=$(spark_checks "$S1" "$RUN" "$MODEL_S" "$MIN_AVAIL_GIB" "$MASTER_PORT" "$LINK2" spark1 2>&1) ||
    out="FAIL  spark1 ssh: $out"
  echo "$out"
  if grep -q '^FAIL' <<< "$out"; then bad=1; fi
  out=$(spark_checks "$S2" "$RUN" "$MODEL_S" "$MIN_AVAIL_GIB" "" "$LINK1" spark2 2>&1) ||
    out="FAIL  spark2 ssh: $out"
  echo "$out"
  if grep -q '^FAIL' <<< "$out"; then bad=1; fi
  return $bad
}

# ---- start ----

start() {
  log "preflight"
  if ! preflight | tee -a "$WLOG"; then
    log "preflight failed, nothing started"
    return 1
  fi
  journal start ",\"hard_stop\":\"$HARD_STOP\",\"deadline\":\"$DEADLINE\",\"adapters\":\"$(commit_of "$ADAPTERS")\",\"sft\":\"$(commit_of "$SFT")\",\"max_steps\":$MAX_STEPS"
  local h
  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" <<< 'mkdir -p "$1/code/adapters" "$1/data" "$1/logs" "$1/pids"'
    if ! rsync -a --delete --exclude __pycache__ --exclude sft -e "${SSH[*]}" "$ADAPTERS/" "dead@$h:$RUN/code/adapters/" ||
      ! rsync -a --delete --exclude __pycache__ -e "${SSH[*]}" "$SFT/" "dead@$h:$RUN/code/adapters/sft/"; then
      log "code sync to $h failed"
      return 1
    fi
  done
  rsync -a -e "${SSH[*]}" "$TRAIN" "$HELDOUT" "$SCHEMAS" "$SPLIT_MANIFEST" "dead@$S1:$RUN/data/" || {
    log "data sync to spark1 failed"
    return 1
  }
  gate start --budget-h 5

  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" <<< 'cd "$1" || exit 1; : > logs/mem.log; RUN=$1 setsid code/adapters/window/memguard.sh 0 < /dev/null > /dev/null 2>&1 & echo $! > "$1/pids/memguard.pid"'
  done

  local env_=(env RUN="$RUN" FLOOR_MIB="$FLOOR_MIB" C_INCLUDE_PATH="$PYINC" HF_DEACTIVATE_ASYNC_LOAD=1
    NCCL_SOCKET_IFNAME=enp1s0f0np0 PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True CUDA_VISIBLE_DEVICES=0)
  local s2cmd=(/home/dead/envs/train/bin/python code/adapters/pp_stage.py --model "$MODEL_S"
    --split "$SPLIT" --master "$LINK1:$MASTER_PORT" --cuda-fraction "$S1_FRACTION")
  # A resume writes into the run it continues: its checkpoints and its train.jsonl.
  local out=$RUN/sft-${OUT_TAG:-$(date -u +%Y%m%d-%H%M%S)}
  if [ -n "$RESUME" ]; then out=$(dirname "$RESUME"); fi
  local s1cmd=(/home/dead/envs/train/bin/python code/adapters/sft/sft_tooluse.py --model "$MODEL_S"
    --train "data/$(basename "$TRAIN")" --heldout "data/$(basename "$HELDOUT")"
    --schemas "data/$(basename "$SCHEMAS")" --output-dir "$out"
    --pipeline-split "$SPLIT" --pipeline-master "$LINK1:$MASTER_PORT" --cuda-fraction "$S0_FRACTION"
    --epochs "$EPOCHS" --max-steps "$MAX_STEPS" --grad-accum "$GRAD_ACCUM" --learning-rate "$LR"
    --max-len "$MAX_LEN" --save-steps "$SAVE_STEPS" --deadline "$DEADLINE" --tf-eval "$TF_EVAL"
    --tf-eval-limit "$TF_LIMIT")
  if [ -n "$RESUME" ]; then s1cmd+=(--resume-from-checkpoint "$RESUME"); fi
  rsh "$S2" "$RUN" "${env_[@]}" code/adapters/window/stage-run.sh stage1 "$BELOW_S2" -- "${s2cmd[@]}" \
    <<< 'set -m; cd "$1" || exit 1; shift; setsid "$@" < /dev/null >> logs/stage1.log 2>&1 &'
  rsh "$S1" "$RUN" "${env_[@]}" code/adapters/window/stage-run.sh trainer "$BELOW_S1" -- "${s1cmd[@]}" \
    <<< 'set -m; cd "$1" || exit 1; shift; setsid "$@" < /dev/null >> logs/trainer.log 2>&1 &'
  sleep 2
  log "stage 1 on spark2 and the SFT trainer on spark1 started under gb10-watchdog (logs $RUN/logs/{stage1,trainer}.log)"
  journal launched
  export DRY HARD_STOP
  setsid "$SELF" watch < /dev/null >> "$LRUN/logs/watch.log" 2>&1 &
  echo $! > "$LRUN/pids/watch.pid"
  log "watch pid $(cat "$LRUN/pids/watch.pid"), trainer deadline $DEADLINE, hard stop $HARD_STOP"
}

# ---- watch: stop rules ----

watch() {
  local hard t_rc s_rc
  hard=$(date -d "$HARD_STOP" +%s)
  log "watch: every ${WATCH_EVERY} s, hard stop $HARD_STOP"
  while :; do
    sleep "$WATCH_EVERY"
    if [ "$(date +%s)" -ge "$hard" ]; then
      stop "hard stop $HARD_STOP"
      return
    fi
    t_rc=$(rsh "$S1" "$RUN" <<< 'cat "$1/logs/trainer.rc" 2>/dev/null || echo -')
    s_rc=$(rsh "$S2" "$RUN" <<< 'cat "$1/logs/stage1.rc" 2>/dev/null || echo -')
    case ${t_rc:--} in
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
    case ${s_rc:--} in
      # Stage 1 exits 0 when the trainer tells it to: the trainer's own rc decides, next round.
      - | 0) ;;
      99)
        stop "gb10-watchdog killed stage 1 on spark2 (exit 99)"
        return
        ;;
      *)
        stop "stage 1 exited $s_rc"
        return
        ;;
    esac
  done
}

# ---- stop: hand the Sparks back ----

spark_stop() {
  # $1 host, $2 stage name, $3 seconds to wait after INT
  rsh "$1" "$RUN" "$2" "$3" << 'EOF'
run=$1 name=$2 wait_s=$3 f=$1/pids/$2.pid
if [ -f "$f" ] && kill -0 "$(cat "$f")" 2>/dev/null; then
  pid=$(cat "$f")
  kill -INT "$pid"
  for _ in $(seq 1 "$wait_s"); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
  if kill -0 "$pid" 2>/dev/null; then kill -TERM "$pid"; sleep 30; fi
  if kill -0 "$pid" 2>/dev/null; then pkill -KILL -s "$pid"; sleep 2; fi
fi
echo "$name rc $(cat "$run/logs/$name.rc" 2>/dev/null || echo none)"
EOF
}

stop() {
  local reason=${1:-manual} h msg hand=ok
  log "STOP: $reason"
  journal stop ",\"reason\":\"$reason\""
  if [ "${WATCHING:-0}" != 1 ] && alive "$LRUN/pids/watch.pid"; then
    kill "$(cat "$LRUN/pids/watch.pid")" 2> /dev/null
  fi
  # The trainer first: on SIGINT it finishes the step and saves, which needs stage 1 still up.
  spark_stop "$S1" trainer "$STOP_WAIT_TRAINER" | tee -a "$WLOG"
  spark_stop "$S2" stage1 60 | tee -a "$WLOG"
  for h in "$S1" "$S2"; do
    rsh "$h" "$RUN" <<< 'f=$1/pids/memguard.pid; [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null; rm -f "$f"'
  done
  for h in "$S1" "$S2"; do
    msg=$(
      rsh "$h" "$RUN" << 'EOF'
left=0
for f in "$1"/pids/*.pid; do [ -e "$f" ] && kill -0 "$(cat "$f")" 2>/dev/null && left=$((left + 1)); done
apps=$(nvidia-smi --query-compute-apps=pid --format=csv,noheader 2>/dev/null | grep -c .)
echo "$(hostname) MemAvailable $(awk '/^MemAvailable:/{print int($2/1048576)}' /proc/meminfo) GiB, GPU processes $apps, own processes left $left"
EOF
    )
    log "$msg"
    case $msg in *"GPU processes 0, own processes left 0") ;; *) hand=FAIL ;; esac
  done
  if [ "$hand" = ok ]; then
    msg="HANDBACK: window stopped ($reason). Sparks free - cc@dead may restart Mia."
  else
    msg="HANDBACK BLOCKED: window stopped ($reason) but processes are left, see $WLOG"
  fi
  log "$msg"
  echo "$msg" > "$LRUN/handback.txt"
  journal handback ",\"state\":\"$hand\""
  rm -f "$LRUN/pids/watch.pid"
  fetch
}

# Copy the run's records and adapters back to lab2x1 (no model weights).
fetch() {
  mkdir -p "$LRUN/spark1" "$LRUN/spark2"
  rsync -a --exclude 'serve-stage0-*' --exclude code --exclude data -e "${SSH[*]}" "dead@$S1:$RUN/" "$LRUN/spark1/" ||
    log "fetch from spark1 failed"
  rsync -a --exclude code -e "${SSH[*]}" "dead@$S2:$RUN/logs" "dead@$S2:$RUN/watchdog.log" "$LRUN/spark2/" 2> /dev/null ||
    log "fetch from spark2 incomplete"
  log "records and adapters in $LRUN/spark1"
}

status() {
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
t=$(ls -dt "$1"/sft-* 2>/dev/null | head -1)
[ -n "$t" ] && tail -n 2 "$t/train.jsonl" 2>/dev/null | cut -c1-300
tail -n 2 "$1/watchdog.log" 2>/dev/null
EOF
  done
  [ -f "$LRUN/pids/watch.pid" ] && alive "$LRUN/pids/watch.pid" && echo "lab2x1 watch alive"
  [ -f "$LRUN/handback.txt" ] && cat "$LRUN/handback.txt"
  return 0
}

# Step time and the 2-epoch projection from a run's train.jsonl (default: the newest fetched run).
projection() {
  local f=${1:-}
  if [ -z "$f" ]; then
    f=$(find "$LRUN/spark1" -name train.jsonl -printf '%T@ %p\n' 2> /dev/null | sort -n | tail -1 | cut -d' ' -f2-)
  fi
  if [ -z "$f" ] || [ ! -s "$f" ]; then
    echo "no train.jsonl under $LRUN/spark1" >&2
    return 1
  fi
  python3 -I - "$f" "$EPOCHS" "$GRAD_ACCUM" "$HARD_STOP" "${TRAINER_MARGIN_MIN:-10}" << 'EOF'
import json, statistics, sys
path, epochs, ga, margin = sys.argv[1], float(sys.argv[2]), int(sys.argv[3]), int(sys.argv[5])
ev = [json.loads(x) for x in open(path)]
data = next(e for e in ev if e.get("event") == "data")
loaded = next((e["secs"] for e in ev if e.get("event") == "loaded"), None)
steps = [e for e in ev if "step_s" in e]
tf = [e for e in ev if e.get("event") == "tf_eval"]
if len(steps) < 2:
    sys.exit(f"{len(steps)} step(s) in {path}: not enough to project")
times = [e["step_s"] for e in steps[1:]]
med = statistics.median(times)
ga = data.get("rows_per_step", ga)
total_steps = int(epochs * data["train_rows"] // ga)
tok_per_step = data["train_tokens"] / data["train_rows"] * ga
train_h = total_steps * med / 3600
tf_s = None
if tf:
    t = tf[0]
    tf_s = t["secs"] / t["rows"] * data["heldout_rows"]
window_h = 5 - margin / 60
need_h = train_h + (loaded or 0) / 3600 + 2 * (tf_s or 0) / 3600
print(f"steps measured {len(steps)} (step 1 {steps[0]['step_s']} s left out), median {med:.1f} s, "
      f"min {min(times):.1f}, max {max(times):.1f}")
print(f"~{tok_per_step:.0f} tokens/step -> {tok_per_step / med:.0f} tokens/s")
print(f"model load {loaded} s; teacher-forced eval {tf_s and round(tf_s)} s per pass over {data['heldout_rows']} rows")
print(f"2 epochs = {total_steps} steps x {med:.1f} s = {train_h:.2f} h training; with load and 2 eval passes {need_h:.2f} h")
print(f"window 01:00 -> trainer deadline: {window_h:.2f} h -> " + ("FITS" if need_h <= window_h else
      f"DOES NOT FIT: re-plan (1 epoch = {train_h / 2:.2f} h)"))
EOF
}

# ---- dry run: 10 real steps on the Sparks (12-27 evening, Mia stopped) ----

dry_run() {
  if [ "${DRY:-0}" != 1 ]; then
    DRY=1 exec "$SELF" dry-run
  fi
  rm -f "$LRUN/handback.txt"
  rsh "$S1" "$RUN" <<< 'rm -rf "$1"/sft-* "$1/logs" "$1/pids" "$1/gate.jsonl" "$1/watchdog.log"'
  rsh "$S2" "$RUN" <<< 'rm -rf "$1/logs" "$1/pids" "$1/watchdog.log"'
  OUT_TAG=dry start || return 1
  while alive "$LRUN/pids/watch.pid"; do sleep 20; done
  cat "$LRUN/handback.txt"
  projection "$LRUN/spark1/sft-dry/train.jsonl"
  if [ "${RESUME_TEST:-0}" = 1 ] && [ -d "$LRUN/spark1/sft-dry/checkpoint-$MAX_STEPS" ]; then
    log "resume test: 2 more steps from checkpoint-$MAX_STEPS"
    local ck=$MAX_STEPS
    MAX_STEPS=$((ck + 2))
    TF_EVAL=none
    RESUME=$RUN/sft-dry/checkpoint-$ck
    start || return 1
    while alive "$LRUN/pids/watch.pid"; do sleep 20; done
    grep -E '"event":"(resume|checkpoint|final)"' "$LRUN/spark1/sft-dry/train.jsonl" | tail -4
  fi
}

case ${1:-} in
  preflight) preflight ;;
  start) start ;;
  watch) WATCHING=1 watch ;;
  status) status ;;
  stop) stop "${2:-manual}" ;;
  fetch) fetch ;;
  projection) projection "${2:-}" ;;
  ack-mia)
    echo "${2:?ack-mia 'what cc@dead said, e.g. dm #N 00:55 Mia stopped'} ($(date '+%F %T'))" > "$LRUN/mia-stopped.ack"
    journal mia-ack
    ;;
  dry-run) dry_run ;;
  *)
    echo "usage: $(basename "$0") preflight|start|status|stop [reason]|fetch|projection [train.jsonl]|ack-mia TEXT|dry-run" >&2
    exit 2
    ;;
esac
