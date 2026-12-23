# The guard behind every fake daemon the shell suites start, and the reason a run leaves none.
#
# `tests/support/lbt_stub.py` is the fake's own way out; this is the mechanism beside it, and the
# only one that reaches a fake the run still holds a pid for: SIGKILL to the whole process group.
# A suite sources it, points it at the run directory every fake names in its argv, and calls
# `leak_guard` from its own trap:
#
#   . "$ROOT/tests/support/leak-guard.sh"
#   guard_setup "$T"
#   trap 'leak_guard; rm -rf "$T"' EXIT
#
# shellcheck shell=bash

LEAK_ROOT=""
# One fake's bounded life, handed to the stub along with `LBT_OWNER`. A run that dies past its trap
# takes its fakes with it through those two; this file is what it cannot reach then.
LBT_TTL="${LBT_TTL:-600}"

guard_setup() { # guard_setup DIR -- DIR is this run's own directory
  LEAK_ROOT="$1"
  # This run's pid, unless a run already owns it: a child run's fakes answer to the outer one, so a
  # case can hold a fake to the guard alone and prove the owner poll is not what ended it.
  [ -n "${LBT_OWNER:-}" ] || LBT_OWNER=$$
  export LBT_OWNER LBT_TTL
}

fake_pid() { # fake_pid PID -- register a fake. A file, not a variable: a spawner run through
  # `$(...)` is a subshell, and a variable it set would be gone by the time the guard needed it -
  # which is how the `--deaf` daemon of a whole section escaped the guard that was supposed to hold.
  [ -n "$LEAK_ROOT" ] || return 0
  printf '%s\n' "$1" >> "$LEAK_ROOT/fakes"
}

fake_kill() { # fake_kill PID -- SIGKILL a fake and its group: a deaf fake refuses SIGTERM, and a
  # kill of the leader alone leaves every worker it forked listening on the run's socket.
  case "${1:-}" in '' | 0 | *[!0-9]*) return 0 ;; esac # `kill -9 -0` is the caller's own group
  kill -9 -- "-$1" 2> /dev/null || true
  kill -9 "$1" 2> /dev/null || true
}

leak_guard() { # every fake of this run: the registered ones, then any the register lost
  local _fake
  if [ -n "$LEAK_ROOT" ] && [ -f "$LEAK_ROOT/fakes" ]; then
    while read -r _fake; do
      [ -n "$_fake" ] && fake_kill "$_fake"
    done < "$LEAK_ROOT/fakes"
  fi
  # Nothing else on the box has this run's directory in its argv, so a fake the register never saw
  # - one the launcher started itself - is still found by it. `LBT_SWEEP` and not `awk -v d=...`:
  # the sweeper's own argv would otherwise carry the pattern, match itself, and end the sweep
  # before it printed the pid it was looking for.
  ps -eo pid=,args= 2> /dev/null | LBT_SWEEP="$LEAK_ROOT/" \
    awk 'index($0, ENVIRON["LBT_SWEEP"]) { print $1 }' |
    while read -r _fake; do
      [ -n "$_fake" ] && fake_kill "$_fake"
    done
  return 0
}
