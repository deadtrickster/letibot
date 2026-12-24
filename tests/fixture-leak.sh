#!/usr/bin/env bash
# The fake daemons of the shell suites may not outlive the run that started them. Measured
# 2026-12-23 on lab1x2: ten `python3 <tmp>/bin/harnessd --workspace <tmp>/deaf` processes, between
# four hours and five days old — the `--deaf` stub of `tests/launcher.sh`, left behind by runs that
# never reached their own kill. This suite judges the two files that make that impossible:
# `tests/support/lbt_stub.py` (the fake's own ways out) and `tests/support/leak-guard.sh` (the
# guard behind it). Every fake here IGNORES SIGTERM, so no case passes by being polite.
#   tests/fixture-leak.sh          # from the repo root; exits non-zero on a failure
set -u
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
T="$(mktemp -d)"
# shellcheck source=tests/support/leak-guard.sh
. "$ROOT/tests/support/leak-guard.sh"
guard_setup "$T"
trap 'leak_guard; rm -rf "$T"' EXIT
trap 'leak_guard; rm -rf "$T"; exit 143' TERM

STUB="$ROOT/tests/support/lbt_stub.py"
fails=0
if ! command -v python3 > /dev/null 2>&1; then
  echo "skip fixture-leak: no python3 to be the fake daemon — THIS IS NOT A PASS"
  exit 0
fi

ok() { echo "ok   $1"; }
no() {
  echo "FAIL $1"
  fails=$((fails + 1))
}
# An empty or zero pid is never "up": `kill -0 0` would ask about the caller's whole group.
up() { [ -n "${1:-}" ] && [ "$1" != 0 ] && kill -0 "$1" 2> /dev/null; }
gone() { ! up "${1:-}"; }
# wait_gone PID -- until the pid leaves the table. The bound is a bound and never the point: a
# fake that leaves on its own does it in one poll, and a loaded box schedules it later.
wait_gone() {
  local i=0
  while [ "$i" -lt 200 ]; do
    gone "$1" && return 0
    sleep 0.05
    i=$((i + 1))
  done
  gone "$1"
}

# --- 1. the guard ends a deaf fake a case never killed --------------------------------------
# The Drop-guard shape: the fake is still up when the run aborts (here `exit 7`, the way a
# panicking case unwinds into its trap), and the guard is the only thing between it and four days
# on a socket. The fake keeps the OUTER run as its owner on purpose: if the guard did nothing, the
# owner poll would not come to the rescue either, so this measures the guard and not a leak.
abort_rc=0
bash -c '
  . "$1/tests/support/leak-guard.sh"
  guard_setup "$2"
  trap "leak_guard; exit 7" EXIT
  python3 "$3" --deaf --socket "$2/c1.sock" > /dev/null 2>&1 &
  fake_pid $!
  printf "%s\n" "$!" > "$2/c1.pid"
  exit 7' _ "$ROOT" "$T" "$STUB" || abort_rc=$?
c1="$(cat "$T/c1.pid" 2> /dev/null || true)"
if wait_gone "$c1"; then
  ok "a run that aborts takes its deaf fake with it (the guard, not the owner poll)"
else
  no "a run that aborts takes its deaf fake with it: pid ${c1:-none} is still listening"
fi
if [ "$abort_rc" = 7 ]; then
  ok "  ...and that run really aborted, rather than reaching a kill of its own"
else
  no "  ...and that run really aborted: exit ${abort_rc:-0}, wanted 7"
fi

# --- 2. a fake whose owner is killed leaves on its own --------------------------------------
# `kill -9` leaves the owner no trap to run, so this is the case the guard cannot reach, and the
# one that answers "could a SIGKILLed test binary leave one behind?". The fake here answers to the
# intermediate run, which is the one that dies.
bash -c '. "$1/tests/support/leak-guard.sh"; guard_setup "$2"; LBT_OWNER=$$; export LBT_OWNER
  python3 "$3" --deaf --socket "$2/c2.sock" > /dev/null 2>&1 &
  printf "%s\n" "$!" > "$2/c2.pid"
  wait' _ "$ROOT" "$T" "$STUB" &
owner=$!
disown "$owner" # the suite kills this one itself; bash has no need to announce it
for _ in $(seq 1 200); do
  [ -s "$T/c2.pid" ] && break
  sleep 0.05
done
c2="$(cat "$T/c2.pid" 2> /dev/null || true)"
fake_pid "${c2:-0}"
if up "$c2"; then
  ok "the deaf fake is up while its owner lives"
else
  no "the deaf fake is up while its owner lives: pid ${c2:-none}"
fi
kill -9 "$owner" 2> /dev/null || true
if wait_gone "$c2"; then
  ok "a fake whose owner is SIGKILLed exits on its own, with no trap left to run"
else
  no "a fake whose owner is SIGKILLed exits on its own: pid ${c2:-none} is still listening"
fi

# --- 3. a fake nobody claimed an owner for still leaves -------------------------------------
# The bounded life is the backstop for a fake spawned with no owner: otherwise it sits on a
# deleted run's socket for as long as the box is up, which is the report this fix answers.
LBT_TTL=1 python3 "$STUB" --deaf --socket "$T/c3.sock" > /dev/null 2>&1 &
c3=$!
fake_pid "$c3"
if wait_gone "$c3"; then
  ok "a deaf fake reaches its own bounded lifetime and goes, with nothing sent to it"
else
  no "a deaf fake reaches its own bounded lifetime: pid $c3 ignored its LBT_TTL"
fi

# --- 4. the guard kills the group, not only the leader --------------------------------------
# A fake that forked workers survives a kill of its own pid, which is exactly what a Drop guard
# that knows only the child it spawned leaves behind: workers still listening on the run's socket.
# The guard signals the process group, which the fake joined before it forked.
python3 "$STUB" --deaf --children 2 --socket "$T/c4.sock" > "$T/c4.kids" 2>&1 &
c4=$!
disown "$c4"
fake_pid "$c4"
for _ in $(seq 1 200); do
  [ "$(grep -c . "$T/c4.kids" 2> /dev/null || true)" = 2 ] && break
  sleep 0.05
done
kid_a="$(sed -n 1p "$T/c4.kids" 2> /dev/null || true)"
kid_b="$(sed -n 2p "$T/c4.kids" 2> /dev/null || true)"
kill -9 "$c4" 2> /dev/null || true
if up "$kid_a" && up "$kid_b"; then
  ok "a kill of the leader alone leaves the workers up — the leak the group exists for"
else
  no "a kill of the leader alone leaves the workers up: they went with it, so the case below proves nothing"
fi
leak_guard
if wait_gone "$kid_a" && wait_gone "$kid_b"; then
  ok "the guard's signal to the group ends the workers too"
else
  no "the guard's signal to the group ends the workers too: ${kid_a:-?} ${kid_b:-?} are still there"
fi

# --- 5. the sweep finds a fake the register never saw ---------------------------------------
# The daemon the LAUNCHER starts is no pid this suite registered. The only thing naming it is this
# run's own directory, which is in its argv and in no other process on the box.
python3 "$STUB" --deaf --socket "$T/c5.sock" > /dev/null 2>&1 &
c5=$!
disown "$c5"
leak_guard
if wait_gone "$c5"; then
  ok "the guard finds a fake no register entry names, by this run's directory"
else
  no "the guard finds a fake no register entry names: pid $c5 is still listening"
fi

# --- 6. the guard touches nothing that is not this run's ------------------------------------
# A registered pid can be recycled, and another run's directory can share this one's prefix: a
# guard that signals either takes down a test running beside it.
sleep 30 &
stranger=$!
fake_pid "$stranger"
python3 -c 'import time; time.sleep(30)' "${T}-other/c6" &
sibling=$!
leak_guard
if up "$stranger" && up "$sibling"; then
  ok "the guard leaves a registered pid and a sibling run's process that do not name this run"
else
  no "the guard leaves what is not this run's: ${stranger} or ${sibling} was killed"
fi
# An empty run directory would make every path on the box look like this run's.
LEAK_ROOT="" leak_guard
if up "$stranger" && up "$sibling"; then
  ok "a guard with no run directory signals nothing"
else
  no "a guard with no run directory signals nothing: ${stranger} or ${sibling} was killed"
fi
kill -9 "$stranger" "$sibling" 2> /dev/null || true

if [ "$fails" = 0 ]; then
  echo "fixture-leak: all cases passed"
else
  echo "fixture-leak: $fails case(s) failed"
fi
exit "$fails"
