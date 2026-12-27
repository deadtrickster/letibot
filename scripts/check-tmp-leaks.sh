#!/bin/bash
# A crate's tests must leave nothing behind. Runs `cargo test -p <crate>` with TMPDIR at a fresh
# directory of its own, then fails naming every entry left there, every new entry in /tmp itself
# whose name is one of ours (code that writes `/tmp` literally, not via TMPDIR), and every process
# the run left alive.
#
#     bash scripts/check-tmp-leaks.sh <crate> [cargo test args ...]
#
# The /tmp half compares two listings, so another suite running on the box at the same time can
# put a name there; the TMPDIR and process halves are this run's alone. LEAKS_PRIVATE_TMP=1 runs the
# tests in a mount namespace whose /tmp is this run's own, which settles whose a name is; the
# tests that need a namespace of their own skip there, so it is a second look and not the check.
set -u

[ "$#" -ge 1 ] || {
  echo "usage: check-tmp-leaks.sh <crate> [cargo test args ...]" >&2
  exit 2
}
crate=$1
shift

# Names this tree's tests and sessions give what they make in /tmp.
ours='^(letibot|lbt|lb|store|harnessd|head-api|s-|r[0-9]+-|migrate|providers|testenv|shadow|restart-|switch-)'

# Short, because a socket under it has to fit sun_path; see `scratch_root`.
own=$(mktemp -d /tmp/kXXXX) || exit 2
before=$(mktemp) || exit 2
after=$(mktemp) || exit 2
private=
[ -z "${LEAKS_PRIVATE_TMP:-}" ] || private=$own.private
cleanup() {
  chmod -R u+w "$own" 2>/dev/null
  rm -rf "$own" "$before" "$after" ${private:+"$private"}
}
trap cleanup EXIT

# The names directly under a directory, one a line; a glob rather than GNU `find -printf`, which
# macOS does not have.
names_in() {
  for f in "$1"/* "$1"/.[!.]*; do
    if [ -e "$f" ] || [ -L "$f" ]; then
      printf '%s\n' "${f##*/}"
    fi
  done
}

ours_in_tmp() {
  names_in "${private:-/tmp}" | grep -E "$ours" | sort
}

# The live processes that name this run's TMPDIR in their environment or argv. Only pids are
# printed: an environment holds keys. Nothing is found without /proc.
of_this_run() {
  for p in /proc/[0-9]*; do
    if cat "$p/environ" "$p/cmdline" 2>/dev/null | tr '\0' '\n' | grep -qE "$own(/|\$)"; then
      printf '%s\n' "${p##*/}"
    fi
  done
}

# Built first, under the usual TMPDIR: a compiler cache the build starts is not a leak.
cargo test -q -p "$crate" --no-run "$@" || exit
ours_in_tmp >"$before"
if [ -n "$private" ]; then
  mkdir -p "$private/${own##*/}" || exit 2
  TMPDIR=$own bwrap --dev-bind / / --bind "$private" /tmp cargo test -q -p "$crate" "$@"
  rc=$?
  rmdir "$own"
  mv "$private/${own##*/}" "$own"
else
  TMPDIR=$own cargo test -q -p "$crate" "$@"
  rc=$?
fi
# A process told to go is given the time to: what is alive after this was left.
tries=20
while alive=$(of_this_run) && [ -n "$alive" ] && [ "$tries" -gt 0 ]; do
  tries=$((tries - 1))
  sleep 0.5
done
ours_in_tmp >"$after"

# `letibot` and `letibot-gate` are the product's own fixed names, one per box: empty, they are no
# leak, and what is in them is.
for fixed in letibot letibot-gate; do
  rmdir "$own/$fixed" 2>/dev/null
done
left=$(names_in "$own")
new=$(comm -13 "$before" "$after")
# Names with the pid and what follows it cut, so one fixture is one line with a count.
grouped() {
  printf '%s\n' "$1" | sed -E 's/[-_][0-9][0-9a-f-]*(\.|$)/\1/' | sort | uniq -c | sort -rn |
    head -n "${LEAKS_SHOWN:-40}" >&2
}
if [ -n "$left" ]; then
  echo "check-tmp-leaks: $crate left $(printf '%s\n' "$left" | wc -l) entries in its TMPDIR:" >&2
  grouped "$left"
  # What is in them says which test made it.
  find "$own" -mindepth 2 | head -n 20 | sed 's/^/        /' >&2
fi
if [ -n "$new" ]; then
  echo "check-tmp-leaks: $crate left $(printf '%s\n' "$new" | wc -l) new entries in /tmp:" >&2
  grouped "$new"
fi
if [ -n "$alive" ]; then
  echo "check-tmp-leaks: $crate left $(printf '%s\n' "$alive" | wc -l) processes running:" >&2
  for pid in $alive; do
    ps -o pid=,etime=,args= -p "$pid" | cut -c1-160 >&2
    kill -9 "$pid" 2>/dev/null
  done
fi
[ "$rc" -eq 0 ] || exit "$rc"
[ -z "$left" ] && [ -z "$new" ] && [ -z "$alive" ]
