#!/bin/sh
# quick-tests.sh [--print|--print-command]: the quick gate's test step. It reads the paths this run
# changed out of $LETIBOT_GATE_CHANGED (one per line, written by the gate), maps them to the crates
# they belong to, and runs nextest over those crates AND everything that depends on them - so a
# change to a core crate still runs its callers' tests, while a change to one leaf crate does not
# pay for the suite.
#
#     sh scripts/quick-tests.sh                  # run it
#     sh scripts/quick-tests.sh --print          # say what it would aim at, and run nothing
#     sh scripts/quick-tests.sh --print-command  # say the whole command line, one word per line
#
# **The feature set is the one the tree is TESTED in.** A vocabulary test opens with
# `let Some(_) = ...::vocab_gguf() else { return; }`, and a build without `local` answers `None`
# there - so a step that built without it ran none of those tests and passed anyway. R520 found
# thirteen `letibot-harnessd` reds that had sat on main unseen for exactly that: the full gate is
# the only other step that passes `--features local`, and it had produced no verdict in three
# weeks. The clippy step beside this one already builds this feature set, so a branch that cannot
# be built with it is red before this step is reached.
#
# **A skip is never silent.** Where the box holds the vocabulary the full gate measures against,
# this step sets `LETIBOT_REQUIRE_APPARATUS=1`, which turns a missing-apparatus skip into a
# failure; where it does not, it says which apparatus is missing, in the run's own output, rather
# than passing quietly.
#
# **No test can hang the step.** nextest runs each test in a process of its own under
# `.config/nextest.toml`'s `gate` profile, which kills a test still going after ten 60-second
# periods. The profile is named here and never left to whatever `default` has come to.
set -eu
mode=run
case ${1:-} in
  --print) mode=print ;;
  --print-command) mode=print-command ;;
  "") ;;
  *)
    echo "quick-tests: '$1' is not a flag this step takes (--print, --print-command)" >&2
    exit 2
    ;;
esac
changed=${LETIBOT_GATE_CHANGED:-}
if [ -z "$changed" ] || [ ! -f "$changed" ]; then
  # Not "nothing changed": a run that cannot read the list says so rather than gating nothing.
  echo "quick-tests: \$LETIBOT_GATE_CHANGED names no file, so what this run changed is unknown" >&2
  exit 2
fi
# A crate directory's package name, read from its own manifest: the queue's rows name the
# `crates/<dir>` a path is in, and nextest wants the package name (`letibot-tools`).
pkg_of() {
  awk -F'"' '/^\[package\]/ { p = 1; next } /^\[/ { p = 0 } p && $1 ~ /^name *= *$/ { print $2; exit }' \
    "$1/Cargo.toml" 2>/dev/null
}
# What a path can break. Everything is a crate unless it is one of the few places whose reach is
# known: `scripts/` and the root `tests/` are the shell suites, which the tools crate carries; the
# built-in guests are compiled by the harnessd build script; and a manifest or the nextest profile
# reaches every crate, so a change to one runs everything.
pkgs=""
all=no
nothing=yes
while IFS= read -r p; do
  [ -n "$p" ] || continue
  nothing=no
  case $p in
    crates/*/*)
      dir=${p#crates/}
      dir=crates/${dir%%/*}
      name=$(pkg_of "$dir")
      if [ -n "$name" ]; then
        pkgs="$pkgs $name"
      else
        all=yes
      fi
      ;;
    crates/*) all=yes ;;
    scripts/* | tests/*)
      name=$(pkg_of crates/tools)
      [ -n "$name" ] && pkgs="$pkgs $name" || all=yes
      ;;
    plugins/builtin/*)
      name=$(pkg_of crates/harnessd)
      [ -n "$name" ] && pkgs="$pkgs $name" || all=yes
      ;;
    Cargo.toml | Cargo.lock | .config/* | build.rs) all=yes ;;
    # A change that cannot compile anything: prose, the workflows, the licence.
    docs/* | .github/* | LICENSE | *.md) ;;
    *) all=yes ;;
  esac
done <"$changed"
# One package once, in the order it was first named, so the expression a person reads is stable.
# shellcheck disable=SC2086 # a word-split list by design: these are package names, one per word
pkgs=$(printf '%s\n' $pkgs | awk '!seen[$0]++' | tr '\n' ' ')
if [ -n "$pkgs" ] && [ "$all" = yes ]; then
  all=yes
fi
if [ "$all" = yes ]; then
  expr=all\(\)
elif [ -n "${pkgs% }" ]; then
  expr=""
  for n in $pkgs; do
    expr="${expr:+$expr + }rdeps($n)"
  done
elif [ "$nothing" = yes ]; then
  echo "quick-tests: the changed-path list is empty, so no test can be aimed at it" >&2
  exit 2
else
  # Every path was prose: there is nothing in this change for a Rust test to see.
  echo "quick-tests: nothing in this change is Rust (docs, workflows, prose); nothing to run"
  exit 0
fi
if [ "$mode" = print ]; then
  printf '%s\n' "$expr"
  exit 0
fi
# The apparatus a vocabulary test needs, found the way `letibot_tokencore::apparatus` finds it: what
# the run declared, else this home's own copy. `scripts/gate-env.sh` hands a gate's steps
# `LETIBOT_VOCAB_GGUF` when that file is there, so inside a gate this reads the box's vocabulary.
gguf=${LETIBOT_VOCAB_GGUF:-${HOME:-}/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf}
demand=${LETIBOT_REQUIRE_APPARATUS:-}
if [ -z "$demand" ] && [ -f "$gguf" ]; then
  demand=1
fi
case $demand in
  '' | 0)
    echo "quick-tests: NO APPARATUS SWITCH - LETIBOT_REQUIRE_APPARATUS=${demand:-unset} and there is no" >&2
    echo "quick-tests:   vocabulary GGUF at $gguf" >&2
    echo "quick-tests: every test that needs apparatus SKIPS AND COUNTS AS A PASS here, so this run" >&2
    echo "quick-tests: proves less than a gate on a box that has it." >&2
    ;;
esac
# ONE spelling: `set --` is the argv this step runs AND the words `--print-command` prints, so a test
# that reads the command line cannot drift from the line that runs.
set -- cargo nextest run --profile gate --features local -E "$expr"
if [ "$mode" = print-command ]; then
  if [ -n "$demand" ]; then
    printf 'LETIBOT_REQUIRE_APPARATUS=%s\n' "$demand"
  fi
  for w in "$@"; do
    printf '%s\n' "$w"
  done
  exit 0
fi
# A box without nextest cannot gate: say so by name rather than letting cargo answer
# `no such command`, which reads like the branch's own fault.
if ! command -v cargo-nextest >/dev/null 2>&1; then
  echo "quick-tests: this step runs 'cargo nextest', and cargo-nextest is not on PATH" >&2
  echo "quick-tests: install it with: cargo install cargo-nextest --locked" >&2
  exit 2
fi
echo "quick-tests: $expr (features: local; LETIBOT_REQUIRE_APPARATUS=${demand:-unset})"
if [ -n "$demand" ]; then
  LETIBOT_REQUIRE_APPARATUS=$demand
  export LETIBOT_REQUIRE_APPARATUS
fi
exec "$@"
