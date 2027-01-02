#!/bin/sh
# gate-env.sh SCRATCH [NAME=VALUE...] COMMAND...: run COMMAND in the gate's clean environment.
# The one builder both gates use: scripts/gate-at.sh runs it, the merge queue embeds it
# (`mergequeue/gate.rs`), so a test sees the same HOME, XDG dirs and doors under either.
set -u
[ $# -ge 2 ] || {
  echo "usage: gate-env.sh SCRATCH [NAME=VALUE...] COMMAND..." >&2
  exit 2
}
S=$1
shift
mkdir -p "$S/home/.cargo" "$S/home/.rustup" "$S/home/.cache/letibot/firecode" "$S/data" "$S/state" "$S/run" || exit 2
chmod 700 "$S/run" || exit 2
real=${HOME:-/nonexistent}
[ -f "$real/.gitconfig" ] && cp "$real/.gitconfig" "$S/home/.gitconfig"
# Remote-host tests need the hosts and their keys. Copies, read-only, of the files hosts.toml
# names: a linked keys directory would let a test write the operator's keys.
c=$real/.config/letibot
if [ -f "$c/hosts.toml" ]; then
  mkdir -p "$S/home/.config/letibot/keys" || exit 2
  for f in hosts.toml known_hosts; do
    [ -f "$c/$f" ] && cp "$c/$f" "$S/home/.config/letibot/$f" && chmod 444 "$S/home/.config/letibot/$f"
  done
  sed -n 's|^[[:space:]]*key[[:space:]]*=[[:space:]]*"~/\.config/letibot/keys/\([^"/]*\)".*|\1|p' "$c/hosts.toml" |
    while IFS= read -r k; do
      for f in "$k" "$k.pub"; do
        [ -f "$c/keys/$f" ] && cp "$c/keys/$f" "$S/home/.config/letibot/keys/$f" && chmod 400 "$S/home/.config/letibot/keys/$f"
      done
    done
fi
# The step's runtime dir: the caller's XDG_RUNTIME_DIR= pair, else the scratch one.
run=$S/run
for a in "$@"; do
  case $a in
    XDG_RUNTIME_DIR=*) run=${a#XDG_RUNTIME_DIR=} ;;
    *=*) ;;
    *) break ;;
  esac
done
# `systemd-run --user` dials the user manager at $XDG_RUNTIME_DIR/systemd/private. That one socket
# is linked into the step's runtime dir, so letibot's sockets in the real one stay out of reach.
# No session bus: it carries the keyring.
m=${XDG_RUNTIME_DIR:-}/systemd/private
if [ -S "$m" ]; then
  mkdir -p "$run/systemd" && ln -sf "$m" "$run/systemd/private" || exit 2
fi
# The command line is rebuilt in front of the caller's NAME=VALUE pairs, so the caller's win. A
# gate a test starts takes a lock of its own, never the box's one the outer gate holds.
# TMUX_TMPDIR is the step's own runtime dir: tmux's default socket directory is /tmp/tmux-<uid>,
# which is the OPERATOR's server - a test's `tmux kill-server` there killed their byobu on
# 2026-11-19. TMUX itself is dropped with the rest of the environment (`env -i`), so a step
# cannot believe it is inside a session either.
set -- HOME="$S/home" XDG_DATA_HOME="$S/data" XDG_STATE_HOME="$S/state" XDG_RUNTIME_DIR="$S/run" \
  LETIBOT_GATE_LOCK="$S/gate.lock" TMUX_TMPDIR="$S/run" \
  CARGO_HOME="${CARGO_HOME:-$real/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$real/.rustup}" "$@"
# The read-only apparatus the tests measure against, by the variables they read: the caller's
# value, else the box's file under the real HOME, and only when it is there. The llama pair is the
# operator's own build recipe, and `build/bin` is the directory that recipe names.
for a in \
  "LETIBOT_VOCAB_GGUF=$real/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf" \
  "LETIBOT_GLM_GGUF=$real/models/glm-5.3-flash/GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf" \
  "LETIBOT_CALIBRATION=$real/.local/share/letibot/calibration" \
  "LETIBOT_LLAMA_DIR=$real/Projects/llama.cpp" \
  "LETIBOT_LLAMA_LIB=$real/Projects/llama.cpp/build/bin"; do
  n=${a%%=*}
  eval "v=\${$n:-}"
  [ -n "$v" ] || v=${a#*=}
  [ -e "$v" ] && set -- "$n=$v" "$@"
done
# **The gate's cargo is cargo.** MEASURED 2026-11-30: `cargo` first on PATH is `~/.local/bin/cargo`
# (scratch-wrap), which sets `RUSTC_WRAPPER=sccache` - and the first compile of a gate run then
# STARTS the sccache server, a process that lives for hours and inherits this run's `TMPDIR`
# (`/var/tmp/letibot-gate/<run>`), which the gate removes when the run ends. Every later compile
# on the box died with `sccache: Failed to create temp dir ... No such file or directory` (main
# red at c2376d386, the clippy step; the server had been started at 09:33 by a run whose directory
# a daemon restart removed). The gate's landing tree has a warm target of its own, so it loses
# nothing by calling cargo itself; the wrapper stays what every build outside the gate uses.
PATH="${CARGO_HOME:-$real/.cargo}/bin:$PATH"
export PATH
# Kept from the caller by name: the gate's own refusals file and, above, the apparatus paths, the
# two facts that say what the run is compared against (`LETIBOT_GATE_BASE`, and the file of changed
# paths `LETIBOT_GATE_CHANGED` names), and nothing else of LETIBOT_*. No keys, sockets,
# XDG_CONFIG_HOME or XDG_CACHE_HOME.
# **Not kept, on purpose: `LETIBOT_TEST_CHANGES_OK` and the `LETIBOT_TEST_CHANGES_ROOM_*` pair.**
# A changed test is carried by a citation of a lead's or the operator's room message, and a queue
# gate has no person in front of it to write one: the reviewer's own `test_changes` verdict is the
# answer there. A word in the daemon's environment must therefore reach no step of either gate -
# `tests/test-changes.sh` holds that. `scripts/check-test-changes.sh` is the hand gate's own rung,
# run outside this environment by `scripts/gate-at.sh`, and it is where an approval is read.
for n in PATH USER LOGNAME LANG LC_ALL TZ TMPDIR CARGO_TARGET_DIR CARGO_BUILD_JOBS \
  NEXTEST_TEST_THREADS RUST_TEST_THREADS LETIBOT_APPARATUS_REFUSALS \
  LETIBOT_GATE_BASE LETIBOT_GATE_CHANGED; do
  eval "has=\${$n+x}"
  # shellcheck disable=SC2154 # assigned by the eval above
  if [ -n "$has" ]; then
    eval "v=\$$n"
    # shellcheck disable=SC2154 # assigned by the eval above
    set -- "$n=$v" "$@"
  fi
done
# **mise's installed tools live under the real HOME, and the clean XDG_DATA_HOME above hides
# them.** `check-fmt` runs shfmt through `mise exec`, and a mise that cannot see its installs
# downloads the tool on every gate — which is a red tip whenever GitHub's unauthenticated rate
# limit is spent (MEASURED 2026-11-28: `0/60 (core)`, `403 Forbidden`, and step 1 failed with
# nothing wrong in the tree). The data dir is read-only here: the gate looks tools up, it does not
# install them, and a missing one still fails by name.
if [ -d "$real/.local/share/mise" ]; then
  set -- "MISE_DATA_DIR=$real/.local/share/mise" "$@"
fi
# **Not here, and measured: `DYLD_FALLBACK_LIBRARY_PATH` cannot carry the llama library to a test
# binary.** A binary with no rpath into llama.cpp has to load it some other way, and this was the
# obvious way (MEASURED 2026-11-29, macOS: it does load with the variable set one hop later). But
# the step never sees it through `exec env -i`: SIP strips `DYLD_*` when the next program is
# Apple's, and both `/usr/bin/env` and the step's own `/bin/sh` are. The step printed it `unset`.
# The cure is the rpath itself, on every package that links the library - `crates/tui/build.rs`.
exec env -i "$@"
