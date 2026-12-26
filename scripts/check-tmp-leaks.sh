#!/bin/bash
# A crate's tests must leave nothing in the temp dir. Runs `cargo test -p <crate>` with TMPDIR at a
# fresh directory of its own, then fails naming every entry left there, and every new entry in
# /tmp itself whose name is one of ours (code that writes `/tmp` literally, not via TMPDIR).
#
#     bash scripts/check-tmp-leaks.sh <crate> [cargo test args ...]
#
# The /tmp half compares two listings, so another suite running on the box at the same time can
# put a name there; the TMPDIR half is this run's alone.
set -u

[ "$#" -ge 1 ] || {
  echo "usage: check-tmp-leaks.sh <crate> [cargo test args ...]" >&2
  exit 2
}
crate=$1
shift

# Names this tree's tests and sessions give what they make in /tmp.
ours='^(letibot|lbt|lb|store|harnessd|head-api|s-|r[0-9]+-|migrate|providers|testenv)'

# Short, because a socket under it has to fit sun_path; see `scratch_root`.
own=$(mktemp -d /tmp/lk-XXXXXX) || exit 2
before=$(mktemp) || exit 2
after=$(mktemp) || exit 2
cleanup() {
  chmod -R u+w "$own" 2>/dev/null
  rm -rf "$own" "$before" "$after"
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
  names_in /tmp | grep -E "$ours" | sort
}

ours_in_tmp >"$before"
TMPDIR=$own cargo test -q -p "$crate" "$@"
rc=$?
ours_in_tmp >"$after"

left=$(names_in "$own")
new=$(comm -13 "$before" "$after")
if [ -n "$left" ]; then
  echo "check-tmp-leaks: $crate left $(printf '%s\n' "$left" | wc -l) entries in its TMPDIR:" >&2
  printf '%s\n' "$left" | sed -E 's/[-_][0-9][0-9a-f-]*$//' | sort | uniq -c | sort -rn | head -40 >&2
fi
if [ -n "$new" ]; then
  echo "check-tmp-leaks: $crate left $(printf '%s\n' "$new" | wc -l) new entries in /tmp:" >&2
  printf '%s\n' "$new" | sed -E 's/[-_][0-9][0-9a-f-]*$//' | sort | uniq -c | sort -rn | head -40 >&2
fi
[ "$rc" -eq 0 ] || exit "$rc"
[ -z "$left" ] && [ -z "$new" ]
