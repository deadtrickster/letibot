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

guard_root_ok() { # the run directory is an absolute directory of its own, never empty or `/`
  case "$LEAK_ROOT" in '' | / | [!/]*) return 1 ;; esac
  [ -d "$LEAK_ROOT" ]
}

ours() { # `PID PGID` of every process of this user whose argv names the run directory
  # `LBT_SWEEP` and not `awk -v`: the sweeper's own argv would carry the pattern and match itself.
  ps -o pid=,pgid=,args= -u "$(id -u)" 2> /dev/null | LBT_SWEEP="$LEAK_ROOT/" \
    awk 'index($0, ENVIRON["LBT_SWEEP"]) { print $1, $2 }'
}

leak_guard() { # SIGKILL every fake of this run, and nothing that is not one
  # A fake is a process whose argv names this run's directory, so a recycled pid in the register
  # is never signalled. Its group goes with it: a deaf fake refuses SIGTERM, and its workers
  # outlive a kill of the leader alone. A registered leader already gone still names its group.
  # The guard's own shell and its group are never a fake's.
  local _pid _pgid _reg _found _self
  guard_root_ok || return 0
  _found="$(ours)"
  [ -n "$_found" ] || return 0
  _self="$(ps -o pgid= -p "$$" 2> /dev/null | tr -d ' ')"
  while read -r _pid _pgid; do
    [ "$_pid" = "$$" ] && continue
    kill -9 "$_pid" 2> /dev/null || true
    [ "$_pid" = "$_pgid" ] && [ "$_pgid" != "$_self" ] && kill -9 -- "-$_pgid" 2> /dev/null
  done <<< "$_found"
  [ -f "$LEAK_ROOT/fakes" ] || return 0
  while read -r _reg; do
    case "$_reg" in '' | 0 | 1 | "$_self" | *[!0-9]*) continue ;; esac
    while read -r _pid _pgid; do
      [ "$_pgid" = "$_reg" ] && kill -9 -- "-$_reg" 2> /dev/null && break
    done <<< "$_found"
  done < "$LEAK_ROOT/fakes"
  return 0
}
