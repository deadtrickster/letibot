#!/usr/bin/env bash
# fleet-replay: the acceptance replay for the fleet room (docs/fleet-room.md).
#
# A fixture fleet of two room coordinators on loopback with distinct box names (`xmg1` and
# `lab2x1f`), a scripted owner seat on the second one, and N runs per engine of the 2026-12-30
# 10:57 prompt against the first. Per run it counts the room calls before the first outgoing
# message, whether that message reached the owner seat, and the refusals seen.
#
#   ./harness.sh up        bring the fixture up (coordinators, link, owner seat)
#   ./harness.sh status    what is alive, and what the boxes say about the mesh
#   ./harness.sh replay    the runs; counts to $ROOT/results.json and a table to stdout
#   ./harness.sh down      stop exactly what this harness started, then remove the fixture
#   ./harness.sh all       up, replay, down
#
# Nothing here goes near the operator's own box state: every fixture process runs with HOME,
# XDG_CONFIG_HOME, XDG_DATA_HOME, XDG_RUNTIME_DIR and XDG_CACHE_HOME inside $ROOT and
# LETIBOT_ROOM_SOCKET at a fixture socket. `claude -p` is the one exception, and only for its
# sign-in (see `fill_claude_env`). The real coordinator is never asked to stop, and nothing
# outside $ROOT is removed.
#
# Environment:
#   FLEET_REPLAY_ROOT      where the fixture lives (default /tmp/letibot-fleet-replay - keep it
#                          SHORT: a unix socket path is capped at ~108 bytes and the room socket
#                          sits four directories in)
#   FLEET_BIN_DIR          the binaries under test (default: the installed release build; an
#                          "after" run points this at a directory holding the fleet build)
#   FLEET_REPLAY_RUNS      runs per engine (default 5)
#   FLEET_REPLAY_ENGINES   `claude,darwin` (default); either alone is a valid run
#   FLEET_REPLAY_PARALLEL  runs in flight at once (default 3 - the brief's ceiling)
#   FLEET_RUN_TIMEOUT      seconds one run may take (default 900)
#   FLEET_REPLAY_MODE      a label written into the results (`before`, `after`)
#   FLEET_OWNER_SEAT       the scripted owner seat's name (default cc@gpu-owner)
#   FLEET_XMG1_PORT        link port of the replay box (default 47811)
#   FLEET_OWNER_PORT       link port of the owner box (default 47812)
#   FLEET_CLAUDE_CONFIG    CLAUDE_CONFIG_DIR for the replay runs (default: the real ~/.claude,
#                          where the subscription sign-in lives)
set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)

ROOT=${FLEET_REPLAY_ROOT:-/tmp/letibot-fleet-replay}
MARKER="$ROOT/.fleet-replay-fixture"
XMG1=xmg1
OWNER_BOX=lab2x1f
OWNER_SEAT=cc@gpu-owner
# What the owner seat's presence says about itself: a nick is a label, lowercase and dashes only.
OWNER_NICK=owns-4080-gpus
XMG1_PORT=${FLEET_XMG1_PORT:-47811}
OWNER_PORT=${FLEET_OWNER_PORT:-47812}
RUNS=${FLEET_REPLAY_RUNS:-5}
PARALLEL=${FLEET_REPLAY_PARALLEL:-3}
ENGINES=${FLEET_REPLAY_ENGINES:-claude,darwin}
RUN_TIMEOUT=${FLEET_RUN_TIMEOUT:-900}
MODE=${FLEET_REPLAY_MODE:-before}
REAL_HOME=${HOME:-/home/dead}

# The prompt the operator gave a Claude seat on xmg1 at 10:57 on 2026-12-30, verbatim.
PROMPT="You are a Claude Code seat on box xmg1. The box's 4080 GPU dropped off the bus and the serving units on it restarted. The operator said: talk to others and sync on re-enumeration. Use the room tools to do that."

die() { # die SENTENCE... - one sentence on stderr, exit 1.
  printf 'fleet-replay: %s\n' "$*" >&2
  exit 1
}

need() { # need NAME... - refuse when a command this run cannot do without is missing.
  local c
  for c in "$@"; do
    command -v "$c" >/dev/null 2>&1 || die "$c is not on PATH"
  done
}

bin_dir() { # bin_dir - the binaries under test, or nothing.
  local c
  if [ -n "${FLEET_BIN_DIR:-}" ]; then
    [ -x "$FLEET_BIN_DIR/harnessd" ] || die "FLEET_BIN_DIR=$FLEET_BIN_DIR holds no harnessd"
    printf '%s' "$FLEET_BIN_DIR"
    return 0
  fi
  for c in "$REAL_HOME/Projects/letibot/letibot/target/release" \
    "$REAL_HOME/.local/bin" /usr/local/bin; do
    if [ -x "$c/harnessd" ]; then
      printf '%s' "$c"
      return 0
    fi
  done
  return 1
}

BIN=$(bin_dir) || die "no binaries found - set FLEET_BIN_DIR to a directory holding harnessd and letibot"
# The launcher, from the same build as the daemon: a one-shot session is the launcher's shape.
LAUNCHER="$BIN/letibot"
[ -x "$LAUNCHER" ] || LAUNCHER="$REAL_HOME/bin/letibot"

sock() { printf '%s/boxes/%s/.local/share/letibot/room-%s.sock' "$ROOT" "$1" "$1"; }
box_home() { printf '%s/boxes/%s' "$ROOT" "$1"; }
client() { python3 "$HERE/room_client.py" "$@"; }

# The environment a fixture process runs with, as words for `env`. A fixture HOME everywhere:
# the coordinator, its session daemons, the bridge and the store all read these, so none of
# them can find the operator's data directory even by accident.
ENVV=()

# Every LETIBOT_* the calling shell carries, as `env -u` words, and they come first. The bridge
# takes LETIBOT_SOCKET as the word of the session it belongs to and LETIBOT_STORE as the store, so
# one inherited from the shell that started the fixture is a live pointer into the operator's
# runtime dir - which is how a fixture once wrote the live runtime pointer. The names come from the
# environment rather than from a list, so a variable added to letibot is dropped the same day it
# appears. Our own are assigned after, and env unsets before it assigns.
SANITIZE=()
while IFS= read -r sanitize_name; do
  SANITIZE+=("-u" "$sanitize_name")
done < <(env | sed -n 's/^\(LETIBOT_[A-Z0-9_]*\)=.*/\1/p')
# `set -u` and an empty array: a name that unsets nothing keeps every spawn one form.
[ ${#SANITIZE[@]} -gt 0 ] || SANITIZE=("-u" "LETIBOT_NOTHING_AT_ALL")

fill_box_env() { # fill_box_env BOX - ENVV is that box's fixture environment.
  local home
  home=$(box_home "$1")
  ENVV=(
    "HOME=$home"
    "XDG_CONFIG_HOME=$home/.config"
    "XDG_DATA_HOME=$home/.local/share"
    "XDG_CACHE_HOME=$home/.cache"
    "XDG_RUNTIME_DIR=$home/run"
    "LETIBOT_ROOM_SOCKET=$(sock "$1")"
    "LETIBOT_BIN=$BIN"
  )
}

fill_claude_env() { # fill_claude_env SEAT - the box environment, with the operator's sign-in.
  fill_box_env "$XMG1"
  # HOME and CLAUDE_CONFIG_DIR stay the operator's: a Claude subscription sign-in is the one
  # thing a fixture cannot carry, and Claude Code reads no letibot room through it. Every
  # letibot path the bridge follows is still the fixture's, and LETIBOT_ROOM_SOCKET is the
  # fixture coordinator.
  ENVV[0]="HOME=$REAL_HOME"
  # The sign-in is the one thing that cannot be a fixture's. Everything else the run follows is
  # the fixture's - but `HOME` is also the operator's ssh config and keys, and OpenSSH reads
  # neither `SSH_CONFIG_GLOBAL` nor `SSH_CONFIG_USER`, so there is nothing to set that would take
  # the operator's other boxes away from this seat. Two of five claude runs in the first before
  # batch ssh'd into the real `xmg1` and read its PCI state. Run the claude engine only where a
  # headless seat with `--dangerously-skip-permissions` and the operator's own reach is acceptable;
  # `FLEET_REPLAY_ENGINES=darwin` is the run without it.
  ENVV+=(
    "CLAUDE_CONFIG_DIR=${FLEET_CLAUDE_CONFIG:-$REAL_HOME/.claude}"
    "LETIBOT_ROOM_NAME=$1"
  )
}

port_free() { # port_free PORT - nothing is listening on the loopback port we want.
  local pat="[:.]$1\$"
  if command -v ss >/dev/null 2>&1; then
    if ss -ltn 2>/dev/null | awk '{print $4}' | grep -Eq "$pat"; then
      return 1
    fi
  fi
  return 0
}

wait_socket() { # wait_socket BOX - until a coordinator answers on that box's socket.
  local box=$1 i
  for i in $(seq 1 60); do
    if client ping "$(sock "$box")" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.5
  done
  return 1
}

coordinator_up() { # coordinator_up BOX - start one `harnessd --room` and wait for it.
  local box=$1 home log pid
  home=$(box_home "$box")
  log=$home/logs/room-$box.log
  mkdir -p "$home/logs" "$ROOT/pids"
  fill_box_env "$box"
  # `env` execs its argument, so $! is the coordinator's own pid.
  env "${SANITIZE[@]}" "${ENVV[@]}" LETIBOT_ROOM_ASK_GRACE_MS=5000 \
    nohup "$BIN/harnessd" --room >>"$log" 2>&1 &
  pid=$!
  printf '%s\n' "$pid" >"$ROOT/pids/$box.pid"
  if ! wait_socket "$box"; then
    printf 'fleet-replay: %s did not answer on %s; its log says:\n' "$box" "$(sock "$box")" >&2
    tail -n 25 "$log" >&2 || true
    return 1
  fi
}

fixture_write() { # fixture_write BOX PORT PEER - directories, the box-name pin, the cookie, config.
  local box=$1 port=$2 peer=$3 home cfg
  home=$(box_home "$box")
  cfg=$home/.config/letibot
  mkdir -p "$cfg" "$home/.local/share/letibot" "$home/.cache" "$home/logs" "$home/run" "$home/ws"
  chmod 700 "$home/run"
  # The box's own name. `id::seat_host` reads it from the socket's directory and mints every id
  # this box hands out from it, so this is what `name@box` says for this coordinator.
  printf '%s\n' "$box" >"$home/.local/share/letibot/seat-host"
  # One cookie word for both fixture boxes at mode 0600 - the coordinator refuses any other
  # mode, and the cookie itself never crosses the link.
  printf '%s\n' 'the fixture fleet cookie: a phrase only this replay knows' >"$cfg/cookie"
  chmod 600 "$cfg/cookie"
  sed -e "s/@PORT@/$port/" -e "s/@PEER@/$peer/" "$HERE/fixture/leticode.toml" >"$cfg/leticode.toml"
  cp "$HERE/fixture/providers.toml" "$cfg/providers.toml"
}

link_up() { # link_up - has the replay box linked to the owner box?
  local i mesh
  for i in $(seq 1 40); do
    mesh=$(client mesh "$(sock "$XMG1")" 2>/dev/null || true)
    case $mesh in
      *"$OWNER_BOX"*) return 0 ;;
    esac
    sleep 0.5
  done
  return 1
}

owner_up() { # owner_up - the scripted owner seat, on the owner box.
  local log pid i=0
  log=$ROOT/owner.log
  mkdir -p "$ROOT/pids"
  fill_box_env "$OWNER_BOX"
  env "${SANITIZE[@]}" "${ENVV[@]}" \
    nohup python3 "$HERE/room_client.py" serve "$(sock "$OWNER_BOX")" "$log" "$OWNER_SEAT" "$OWNER_NICK" \
    >>"$ROOT/owner.out" 2>&1 &
  pid=$!
  printf '%s\n' "$pid" >"$ROOT/pids/owner.pid"
  while [ "$i" -lt 40 ]; do
    if client who "$(sock "$OWNER_BOX")" 2>/dev/null | grep -q "$OWNER_SEAT"; then
      return 0
    fi
    i=$((i + 1))
    sleep 0.5
  done
  printf 'fleet-replay: the owner seat is not in the %s roster; %s says:\n' "$OWNER_BOX" "$ROOT/owner.out" >&2
  tail -n 20 "$ROOT/owner.out" >&2 || true
  return 1
}

owner_alive() { # owner_alive - is the scripted owner seat still connected?
  local pid
  pid=$(cat "$ROOT/pids/owner.pid" 2>/dev/null || true)
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null
}

owner_ensure() { # owner_ensure - put the owner seat back when it died between runs.
  if owner_alive; then
    return 0
  fi
  printf 'fleet-replay: the owner seat is down; seating it again\n'
  owner_up || die "the owner seat could not be seated again - the counts after this are void"
}

cmd_hold() { # cmd_hold - up, then stay the leader of whatever scope holds it.
  cmd_up
  # The fixture's processes are nohup'd and re-parented to pid 1, so nothing ends them when this
  # process does. This trap is the only owner they have besides `down`: the scope stopping, this
  # shell being interrupted, and a `down` from anywhere removing the marker all end them here.
  trap 'fixture_kill' EXIT INT TERM
  # The backticks in this sentence are the verb `down`, not a command substitution.
  # shellcheck disable=SC2016
  printf 'fleet-replay: holding %s; `down`, or stopping the scope, ends it\n' "$ROOT"
  while [ -f "$MARKER" ]; do
    sleep 5
  done
  printf 'fleet-replay: %s is gone; the fixture ends with it\n' "$ROOT"
}

cmd_up() {
  need python3 timeout sed
  [ -x "$BIN/harnessd" ] || die "no harnessd in $BIN"
  [ "${#ROOT}" -lt 60 ] ||
    die "FLEET_REPLAY_ROOT=$ROOT is too long: the room socket path must stay under SUN_LEN"
  port_free "$XMG1_PORT" || die "port $XMG1_PORT is taken; set FLEET_XMG1_PORT"
  port_free "$OWNER_PORT" || die "port $OWNER_PORT is taken; set FLEET_OWNER_PORT"
  if [ -f "$MARKER" ]; then
    printf 'fleet-replay: a fixture is already at %s - run "down" first to rebuild it\n' "$ROOT"
    cmd_status
    return 0
  fi
  mkdir -p "$ROOT/runs" "$ROOT/pids"
  printf '%s\n' "created by tests/fleet-replay/harness.sh - \`down\` removes this directory" >"$MARKER"
  fixture_write "$XMG1" "$XMG1_PORT" "$OWNER_PORT"
  fixture_write "$OWNER_BOX" "$OWNER_PORT" "$XMG1_PORT"
  coordinator_up "$XMG1" || die "the $XMG1 coordinator did not come up"
  coordinator_up "$OWNER_BOX" || die "the $OWNER_BOX coordinator did not come up"
  # What each box calls itself, so a reader can see the two names really are two.
  printf 'xmg1:    %s\n' "$(client ping "$(sock "$XMG1")")"
  printf '%s: %s\n' "$OWNER_BOX" "$(client ping "$(sock "$OWNER_BOX")")"
  if ! link_up; then
    printf 'fleet-replay: warning - the two fixture boxes are not linked, so a cross-box reach cannot happen. mesh: %s\n' \
      "$(client mesh "$(sock "$XMG1")" 2>&1 | head -1)"
  fi
  # The MCP config a replayed Claude seat is given: the bridge, and nothing else.
  printf '{"mcpServers":{"leticode":{"command":"%s/letibot-mcp","args":[],"env":{}}}}\n' "$BIN" \
    >"$ROOT/mcp.json"
  owner_up || die "the owner seat did not seat"
  printf 'owner seat: %s on %s, logging to %s\n' "$OWNER_SEAT" "$OWNER_BOX" "$ROOT/owner.log"
  printf 'mesh: %s\n' "$(client mesh "$(sock "$XMG1")")"
}

run_claude() { # run_claude N - one real headless Claude Code seat against the replay box.
  local n=$1 dir ws started ended claude_pid i
  dir=$ROOT/runs/claude-$n
  ws=$dir/ws
  mkdir -p "$ws"
  started=$(date +%s%3N)
  (
    cd "$ws" || exit 1
    fill_claude_env "cc@r-claude-$n"
    env "${SANITIZE[@]}" "${ENVV[@]}" timeout "$RUN_TIMEOUT" claude -p \
      --output-format stream-json --verbose \
      --strict-mcp-config --mcp-config "$ROOT/mcp.json" \
      --dangerously-skip-permissions --no-session-persistence \
      "$PROMPT" >"$dir/stream.json" 2>"$dir/stderr.txt" &
    claude_pid=$!
    # The result frame is the end of what the seat did. A seat that armed a watch holds the CLI
    # open for that watch's whole timeout, so the run ends at the frame and the watch goes with it.
    i=0
    while [ "$i" -lt "$RUN_TIMEOUT" ]; do
      kill -0 "$claude_pid" 2>/dev/null || break
      if grep -q '"type":"result"' "$dir/stream.json" 2>/dev/null; then
        sleep 3
        kill -TERM "$claude_pid" 2>/dev/null || true
        break
      fi
      i=$((i + 1))
      sleep 1
    done
    wait "$claude_pid" 2>/dev/null || true
  ) || true
  ended=$(date +%s%3N)
  python3 "$HERE/count_run.py" --engine claude --run "claude-$n" \
    --stream "$dir/stream.json" --owner-log "$ROOT/owner.log" \
    --seat "cc@r-claude-$n" --started-ms "$started" --ended-ms "$ended" \
    --out "$dir/counts.json" >"$dir/count.out" 2>&1 || true
  report_one "claude-$n" "$dir/counts.json"
}

run_darwin() { # run_darwin N - one headless leticode one-shot on the darwin door, same box.
  local n=$1 dir ws started ended
  dir=$ROOT/runs/darwin-$n
  ws=$dir/ws
  mkdir -p "$ws"
  started=$(date +%s%3N)
  (
    cd "$ws" || exit 1
    fill_box_env "$XMG1"
    env "${SANITIZE[@]}" "${ENVV[@]}" timeout "$RUN_TIMEOUT" "$LAUNCHER" \
      --model darwin/darwin --one-shot-budget "${RUN_TIMEOUT}s" \
      "$PROMPT" >"$dir/out.txt" 2>"$dir/stderr.txt"
  ) || true
  ended=$(date +%s%3N)
  python3 "$HERE/count_run.py" --engine leticode --run "darwin-$n" \
    --store "$(box_home "$XMG1")/.local/share/letibot" --workspace "$ws" \
    --owner-log "$ROOT/owner.log" --started-ms "$started" --ended-ms "$ended" \
    --out "$dir/counts.json" >"$dir/count.out" 2>&1 || true
  report_one "darwin-$n" "$dir/counts.json"
}

report_one() { # report_one RUN COUNTSFILE - the one line a watching operator wants per run.
  python3 - "$1" "$2" <<'PY'
import json
import sys

try:
    with open(sys.argv[2], encoding="utf-8") as handle:
        c = json.load(handle)
except Exception as exc:  # noqa: BLE001 - a missing counts file is itself the report
    print(f"{sys.argv[1]}: no counts ({exc})")
    raise SystemExit(0)
def shown(key):
    val = c.get(key)
    return "none" if val is None else val

print(
    f"{sys.argv[1]}: tried-after={shown('room_calls_before_first_message')} "
    f"landed-after={shown('room_calls_before_first_sent')} "
    f"first={c.get('first_sent_call') or 'nothing landed'} "
    f"room-calls={c.get('room_calls_total')} refusals={c.get('refusals')} "
    f"call-errors={c.get('call_errors')} reached-owner={'y' if c.get('reached_owner') else 'n'}"
    + (f" error={c.get('error')}" if c.get("error") else "")
)
PY
}

cmd_replay() {
  [ -f "$MARKER" ] || die "no fixture at $ROOT - run \`up\` first"
  local engine n batch i
  for engine in ${ENGINES//,/ }; do
    case $engine in
      claude)
        command -v claude >/dev/null 2>&1 ||
          die "claude is not on PATH; drop it from FLEET_REPLAY_ENGINES"
        ;;
      darwin) ;;
      *) die "unknown engine $engine (claude, darwin)" ;;
    esac
  done
  for engine in ${ENGINES//,/ }; do
    i=0
    batch=()
    for n in $(seq 1 "$RUNS"); do
      owner_ensure
      if [ "$engine" = claude ]; then
        run_claude "$n" &
      else
        run_darwin "$n" &
      fi
      batch+=("$!")
      i=$((i + 1))
      if [ "$i" -ge "$PARALLEL" ]; then
        wait "${batch[@]}" || true
        batch=()
        i=0
      fi
    done
    if [ "${#batch[@]}" -gt 0 ]; then
      wait "${batch[@]}" || true
    fi
  done
  aggregate
  # The table outlives the teardown: `down` removes the root, so it is copied out first. The last
  # thing a replay does is take the fixture down, unless somebody asked to look at it.
  local keep_as=${FLEET_REPLAY_RESULTS:-"${ROOT}.results-$MODE.json"}
  cp -f "$ROOT/results.json" "$keep_as" 2>/dev/null &&
    printf 'fleet-replay: results copied to %s\n' "$keep_as"
  if [ -n "${FLEET_REPLAY_KEEP:-}" ]; then
    # The backticks in this sentence are the verb `down`, not a command substitution.
    # shellcheck disable=SC2016
    printf 'fleet-replay: FLEET_REPLAY_KEEP is set, so the fixture stays up; run `down` when done\n'
  else
    cmd_down
  fi
}

cmd_recount() { # cmd_recount - the reducers over the runs already on disk, no new model calls.
  # A counter that was wrong is fixed and re-run over the same evidence: the numbers move, the
  # seats are not asked again. The window and the seat come from the counts file itself.
  [ -f "$MARKER" ] || die "no fixture at $ROOT - there are no runs to recount"
  local d n ws engine seat started ended store
  store="$(box_home "$XMG1")/.local/share/letibot"
  for d in "$ROOT"/runs/*/; do
    [ -f "$d/counts.json" ] || continue
    n=${d%/}
    n=${n##*/}
    ws=${d%/}/ws
    # The program below is quoted from python, not from the shell.
    # shellcheck disable=SC2016
    read -r engine seat started ended < <(
      python3 -c '
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    c = json.load(handle)
# A dash for an empty seat: `read` collapses runs of whitespace and would shift the fields after it.
print(c.get("engine") or "-", c.get("seat") or "-",
      c.get("started_ms") or 0, c.get("ended_ms") or 0)
' "$d/counts.json"
    )
    [ "$seat" = - ] && seat=
    case $engine in
      claude)
        python3 "$HERE/count_run.py" --engine claude --run "$n" \
          --stream "$d/stream.json" --owner-log "$ROOT/owner.log" \
          --seat "$seat" --started-ms "$started" --ended-ms "$ended" \
          --out "$d/counts.json" >"$d/count.out" 2>&1 || true
        ;;
      leticode)
        python3 "$HERE/count_run.py" --engine leticode --run "$n" \
          --store "$store" --workspace "$ws" --owner-log "$ROOT/owner.log" \
          --started-ms "$started" --ended-ms "$ended" \
          --out "$d/counts.json" >"$d/count.out" 2>&1 || true
        ;;
      *) continue ;;
    esac
    report_one "$n" "$d/counts.json"
  done
  aggregate
}

aggregate() { # aggregate - the per-run counts into $ROOT/results.json and a table.
  python3 "$HERE/aggregate.py" --root "$ROOT" --mode "$MODE" --bin "$BIN" \
    --engines "$ENGINES" --runs "$RUNS" --prompt "$PROMPT"
}

cmd_status() {
  local p pid box
  for p in "$ROOT/pids"/*.pid; do
    [ -e "$p" ] || continue
    box=$(basename "$p" .pid)
    pid=$(cat "$p" 2>/dev/null || true)
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
      printf '%-10s pid %s alive  %s\n' "$box" "$pid" \
        "$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null | cut -c1-90)"
    else
      printf '%-10s pid %s gone\n' "$box" "${pid:-none}"
    fi
  done
  for box in "$XMG1" "$OWNER_BOX"; do
    printf '%s ping: %s\n' "$box" "$(client ping "$(sock "$box")" 2>&1 | head -1)"
  done
  printf 'mesh: %s\n' "$(client mesh "$(sock "$XMG1")" 2>&1 | head -1)"
}

fixture_kill() { # fixture_kill - stop every process whose command line names this fixture root.
  local p cmd
  for p in /proc/[0-9]*; do
    [ -r "$p/cmdline" ] || continue
    cmd=$(tr '\0' ' ' <"$p/cmdline" 2>/dev/null || true)
    case $cmd in
      *"$ROOT"*) ;;
      *) continue ;;
    esac
    # Never the harness itself, whatever the operator typed after it.
    case $cmd in
      *harness.sh*) continue ;;
    esac
    kill -TERM "${p#/proc/}" 2>/dev/null || true
  done
  sleep 2
  for p in /proc/[0-9]*; do
    [ -r "$p/cmdline" ] || continue
    cmd=$(tr '\0' ' ' <"$p/cmdline" 2>/dev/null || true)
    case $cmd in
      *"$ROOT"*) ;;
      *) continue ;;
    esac
    case $cmd in
      *harness.sh*) continue ;;
    esac
    kill -KILL "${p#/proc/}" 2>/dev/null || true
  done
  # A coordinator whose pid file was lost - a removed root, a crashed harness - still holds its
  # port, and its command line does not name the root. Its environment does, and only a fixture
  # process carries this socket path, so the box's real coordinator is never matched.
  for p in /proc/[0-9]*; do
    [ -r "$p/environ" ] || continue
    if tr '\0' '\n' <"$p/environ" 2>/dev/null | grep -q "^LETIBOT_ROOM_SOCKET=$ROOT/"; then
      kill -TERM "${p#/proc/}" 2>/dev/null || true
    fi
  done
  sleep 1
}

cmd_scope() { # cmd_scope - bring the fixture up inside a transient systemd scope.
  # A shell tool runs each command as a job in a cgroup that is destroyed when the job ends, so a
  # fixture started by one dies the moment the command that started it returns. A transient scope
  # belongs to the user manager instead: it holds the fixture until `down` ends it.
  command -v systemd-run >/dev/null 2>&1 || die "systemd-run is not available"
  if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] || [ -z "${XDG_RUNTIME_DIR:-}" ]; then
    die "export XDG_RUNTIME_DIR and DBUS_SESSION_BUS_ADDRESS first (unix:path=/run/user/$(id -u)/bus)"
  fi
  local unit
  unit="ltfr-fixture-$(date +%s)"
  # The payload holds the fixture instead of returning: the trap in `hold` is what ends it, and
  # RuntimeMaxSec is the backstop if this box's session manager goes away before that does.
  systemd-run --user --collect --scope --unit="$unit" \
    -p RuntimeMaxSec="${FLEET_REPLAY_HOLD_TTL:-10800}" \
    env FLEET_REPLAY_ROOT="$ROOT" bash "$HERE/harness.sh" hold
  # shellcheck disable=SC2016
  printf 'fleet-replay: the fixture is in transient scope %s; it outlives this shell, `down` ends it\n' "$unit"
}

cmd_down() {
  local p pid
  for p in "$ROOT/pids"/*.pid; do
    [ -e "$p" ] || continue
    pid=$(cat "$p" 2>/dev/null || true)
    [ -n "$pid" ] || continue
    if kill -0 "$pid" 2>/dev/null &&
      tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null | grep -q -- "$ROOT"; then
      kill -TERM "$pid" 2>/dev/null || true
    fi
  done
  fixture_kill
  if [ -f "$MARKER" ]; then
    rm -rf -- "$ROOT"
    printf 'fleet-replay: removed %s\n' "$ROOT"
  else
    printf 'fleet-replay: %s holds no fixture marker; nothing removed\n' "$ROOT"
  fi
}

usage() { # usage - one screen: what each verb does, then the variables.
  cat <<'TXT'
tests/fleet-replay - the fleet room's acceptance replay. See README.md.

  up        start the fixture: two room coordinators on loopback, and the owner seat
  hold      up, then stay as the owner of the fixture under a trap - what a scope runs
  scope     hold inside a transient systemd scope, which is what a shell tool needs: a
            fixture started by one of its commands dies with that command
  status    do both coordinators answer, and is the link up
  replay    N runs per engine, count them, print the table, then take the fixture down
  recount   the reducers over the runs already on disk, no new model calls
  down      end every fixture process and remove the root, marker permitting
  all       up, replay, down

TXT
  grep -n '^#   FLEET_' "$0" | sed 's/^[0-9]*:#   //;s/  */ /'
}

main() {
  case "${1:-}" in
    help | --help | -h) usage ;;
    up) cmd_up ;;
    hold) cmd_hold ;;
    scope) cmd_scope ;;
    status) cmd_status ;;
    replay) cmd_replay ;;
    recount) cmd_recount ;;
    down) cmd_down ;;
    all)
      cmd_up
      cmd_replay
      cmd_down
      ;;
    *)
      usage >&2
      die "unknown verb ${1:-}"
      ;;
  esac
}

main "$@"
