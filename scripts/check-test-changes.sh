#!/bin/sh
# R557: a landing that DELETES, RENAMES or REWRITES a test is not GREEN until a person says
# the rewrite is intended. Deleting a test deletes the guarantee it was the only proof of,
# and a reformat is not a rewrite: a test whose assertions are unchanged is not flagged.
#
# The detector is the Rust one — crates/tools/src/testchange.rs, the same code the merge
# reviewer is handed with the diff — so a hand run and a queue run see the same list. This
# script is a thin front over the binary; there is no second implementation to drift.
#
#   usage: check-test-changes.sh BASE [HEAD] [CHANGED...]
#
# BASE and HEAD are any two revs. CHANGED, when given, is the caller's own changed-file list;
# it is only a pre-filter — a file that is not test-shaped cannot hold a test — so a list that
# is too wide is harmless, and one that is too narrow is not. With no list, the script asks git.
#
# Exit 0 nothing flagged · 3 tests changed, so not GREEN · 2 the diff cannot be read.
# LETIBOT_TEST_CHANGES_OK="approved #<seq>: <the reason>" is the approval of the listed changes.
# Since the operator's ruling of 2027-01-01 it is not a sentence the author of the change writes:
# #<seq> is a ROOM MESSAGE, resolved against the room's own log by scripts/room-approval.py, and it
# is accepted only when the LEAD or the OPERATOR wrote it and it names this branch. A wording with
# no citation, a message by the package's own seat, and a lead's word for another branch are all
# UNAPPROVED: the tests still run, and the verdict is not GREEN.
#
# Not a `Merge gate:` step. Those steps are read from the TARGET, so a step added on a branch
# cannot gate the branch that adds it — and the queue would run it on every branch, where the
# reviewer is the one who answers for a changed test. This is the hand gate's own rule.

set -eu

# The refusal every UNAPPROVED path ends with: what a landing has to do to become green, in the
# one place it is written.
not_green() {
  echo ""
  echo "GATE NOT GREEN: a test was deleted, renamed or rewritten over \`$1..$2\`."
  echo "  A deleted test deletes the guarantee it was the only proof of. Either restore it, or"
  echo "  have the lead or the operator approve the rewrite in the room and cite what they said:"
  echo "    LETIBOT_TEST_CHANGES_OK=\"approved #<seq>: <why this rewrite is intended>\" $0 $1 $2"
  echo "  #<seq> is a room message that names this branch, by the lead or by the operator."
}

BASE=${1:-}
HEAD=${2:-origin/main}
if [ $# -gt 0 ]; then shift; fi
if [ $# -gt 0 ]; then shift; fi

if [ -z "$BASE" ]; then
  echo "usage: check-test-changes.sh BASE [HEAD] [CHANGED...]" >&2
  exit 2
fi

repo=$(git rev-parse --show-toplevel 2>/dev/null) || {
  echo "test changes: not inside a git repository" >&2
  exit 2
}

# The changed list: the caller's when it hands one, otherwise git's.
changed=""
if [ $# -gt 0 ]; then
  changed=$*
else
  if ! changed=$(git -C "$repo" diff -z --name-only "$BASE" "$HEAD" 2>/dev/null |
    tr '\0' '\n'); then
    echo "test changes: cannot read \`git diff --name-only $BASE $HEAD\`" >&2
    exit 2
  fi
fi

count=$(printf '%s\n' "$changed" | grep -c . || true)

# The pre-filter is a SUPERSET of what the detector reads (.rs and .sh): skipping a file the
# detector would flag is the one mistake this check cannot make.
if ! printf '%s\n' "$changed" | grep -qE '\.(rs|sh)$'; then
  echo "test changes: nothing test-shaped in $count changed file(s)"
  exit 0
fi

# The binary the gate's own steps built: `cargo test --workspace` builds every bin of the workspace
# in debug, and a release build is what the install step makes. There is no fallback that
# reimplements this: a second detector in awk is a second answer.
bin=""
for c in \
  "${LETIBOT_TEST_CHANGES_BIN:-}" \
  "${CARGO_TARGET_DIR:-}/release/letibot-test-changes" \
  "${CARGO_TARGET_DIR:-}/debug/letibot-test-changes" \
  "$repo/target/release/letibot-test-changes" \
  "$repo/target/debug/letibot-test-changes"; do
  if [ -n "$c" ] && [ -x "$c" ]; then
    bin=$c
    break
  fi
done
if [ -z "$bin" ]; then
  # A repository that does not carry the detector is not this check's business, and `gate-at.sh` is
  # a generic gate: a landing in another project must not go red because THIS project's binary is
  # not in it. Its own source file is how that is told - not by a name that could drift.
  if [ ! -f "$repo/crates/tools/src/testchange.rs" ]; then
    echo "test changes: not this repository's detector - nothing to ask"
    exit 0
  fi
  echo "test changes: cannot tell — no letibot-test-changes binary." >&2
  echo "  build it: cargo build --bin letibot-test-changes" >&2
  exit 2
fi

out=""
rc=0
out=$("$bin" --repo "$repo" "$BASE" "$HEAD" 2>&1) || rc=$?

if [ "$rc" -gt 3 ]; then
  echo "test changes: cannot tell — the detector exited $rc instead of 0, 2 or 3." >&2
  if [ -n "$out" ]; then printf '%s\n' "$out" >&2; fi
  exit 2
fi

if [ "$rc" -eq 2 ]; then
  echo "test changes: cannot tell." >&2
  if [ -n "$out" ]; then printf '%s\n' "$out" >&2; fi
  exit 2
fi

if [ "$rc" -eq 0 ]; then
  if [ -n "$out" ]; then printf '%s\n' "$out"; fi
  exit 0
fi

# Flagged. Only a person's word carries a changed test past this gate - and since 2027-01-01 that
# word is a CITATION of a room message, because a package can write any reason and did: three
# self-approved in one day, one of them "the operator's word" over words the operator never said.
printf '%s\n' "$out"
ok_word=${LETIBOT_TEST_CHANGES_OK:-}
if [ -z "$ok_word" ]; then
  echo "test changes: UNAPPROVED (no approval was offered)"
  not_green "$BASE" "$HEAD"
  exit 3
fi

# The names the cited message has to carry: this branch, and - when the branch is scoped, as a
# package's `pk/<id>/<slug>` is - the package name a person writes instead of the whole ref.
branch=${LETIBOT_TEST_CHANGES_BRANCH:-$(git -C "$repo" rev-parse --abbrev-ref HEAD 2>/dev/null || true)}
pkg=${branch##*/}
names="$branch"
[ "$pkg" = "$branch" ] || names="$names $pkg"

# The resolver travels with this script; a repository that carries the check but not the resolver is
# a tree this rule was not installed into, and that is said rather than passed off as a refusal.
resolver=""
for c in "$(dirname "$0")/room-approval.py" "$repo/scripts/room-approval.py"; do
  if [ -f "$c" ]; then
    resolver=$c
    break
  fi
done
if [ -z "$resolver" ]; then
  echo "test changes: UNAPPROVED (scripts/room-approval.py is not beside this script)"
  not_green "$BASE" "$HEAD"
  exit 3
fi
python=$(command -v python3 || true)
if [ -z "$python" ]; then
  echo "test changes: UNAPPROVED (python3 is not on PATH, so the room citation cannot be read)"
  not_green "$BASE" "$HEAD"
  exit 3
fi

# Two ways the citation is judged. A box with the room log reads the message itself. A box without
# one - a check box the run was sshed to - takes the pair the resolver read where the log IS, and
# that pair is judged by the same two rules: who wrote it, and whether it names this branch. The
# record says which of the two it was, because they are not the same weight.
TAB=$(printf '\t')
# shellcheck disable=SC2086 # $names is split on purpose: the branch and its package are two names.
if [ -n "${LETIBOT_TEST_CHANGES_ROOM_SEQ:-}" ] || [ -n "${LETIBOT_TEST_CHANGES_RESOLVED_BY:-}" ]; then
  line=$("$python" "$resolver" resolved $names 2>&1) || true
else
  line=$("$python" "$resolver" resolve "$ok_word" $names 2>&1) || true
fi
kind=${line%%"$TAB"*}
rest=${line#*"$TAB"}
if [ "$kind" = "approved" ]; then
  seq=${rest%%"$TAB"*}
  rest=${rest#*"$TAB"}
  author=${rest%%"$TAB"*}
  rest=${rest#*"$TAB"}
  origin=${rest%%"$TAB"*}
  cited=${rest#*"$TAB"}
  echo "test changes: APPROVED #$seq by $author — $ok_word"
  echo "  $origin"
  echo "  the cited message: $cited"
  exit 0
fi
why=${rest:-the resolver said nothing}
echo "test changes: UNAPPROVED ($why)"
not_green "$BASE" "$HEAD"
exit 3
