#!/usr/bin/env bash
# **A test-change approval is a room message, not the author's word.** The operator's ruling of
# 2027-01-01: `LETIBOT_TEST_CHANGES_OK` must cite a room message (`approved #<seq>: <reason>`), and
# the check resolves that seq in the room's own log and accepts it only when a LEAD or the OPERATOR
# wrote it and it names this branch. Three packages had self-approved the same day, one of them
# writing "the operator's word" over a sentence the operator never said.
#
# The suite drives `scripts/check-test-changes.sh` over a scratch repository with a stub detector
# that always flags one test, against a scratch room log in the shape the room server appends -
# never the operator's `XDG_RUNTIME_DIR`, `~/.local/share/letibot` or the box's real chat log.
#
#   tests/test-changes.sh    # from the repo root; exits non-zero on a failure
set -u
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
CHECK="$ROOT/scripts/check-test-changes.sh"
GATE_ENV="$ROOT/scripts/gate-env.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT

# The branch the run is judged on: a package's scoped branch, whose package name is its last
# segment. The lead's message names that slug, not the whole ref.
BRANCH='pk/1234/test-approval-needs-a-message'
PKG='test-approval-needs-a-message'

mkdir -p "$T/bin" "$T/home/.local/share/letibot" "$T/room"
# The stub detector: the same exit code and the same shape the real one prints, so the check's own
# reading of it is what is judged here. No cargo is started by any case below.
cat > "$T/bin/detector" << 'STUB'
#!/bin/sh
echo 'deleted  src/lib.rs#keeps_the_last_record'
echo 'flagged 1 unreadable 0'
exit 3
STUB
chmod +x "$T/bin/detector"

# A repository on the package's branch with one .rs file, so the check reaches the detector.
git init -q -b "$BRANCH" "$T/repo"
git -C "$T/repo" config user.name tester
git -C "$T/repo" config user.email tester@example.invalid
git -C "$T/repo" config commit.gpgsign false
mkdir -p "$T/repo/src"
printf 'the repository the suite runs in\n' > "$T/repo/README"
git -C "$T/repo" add README
git -C "$T/repo" commit -qm first
printf '#[test]\nfn keeps_the_last_record() {}\n' > "$T/repo/src/lib.rs"
git -C "$T/repo" add src/lib.rs
git -C "$T/repo" commit -qm "the test that is flagged"

# One message of the room's own append-only log: the line `room_read` reads back, as the room
# server writes it. The texts hold no quote and no backslash, so the line is valid JSON as it stands.
say() { # say SEQ AUTHOR KIND ROOM TEXT
  # One format argument: a second quoted string after it is an operand of printf, not more format.
  printf '{"msg":{"request":"suite","message":{"seq":%s,"ts":1,"room":"%s","author":"%s","kind":"%s","to":null,"thread":null,"refs":[],"text":"%s"}}}\n' \
    "$1" "$4" "$2" "$3" "$5" >> "$T/home/.local/share/letibot/room-testhost.chat"
}
# A package seat's own word about this branch: the thing the ruling is about.
say 11 s-1798000000000000001 session dm "approved: $PKG - the rewrite is intended, on my authority"
# The lead, approving a DIFFERENT branch: not this run's approval to reuse.
say 12 cc@letibot-d5d external dm "approved: another-package-entirely - the rewrite is intended"
# The lead, naming this branch's package: the approval this run may carry.
say 13 cc@letibot-d5d external dm "approved: $PKG - 3 rewritten bodies in gate_at.rs are intended, nothing deleted"
# The operator's own word, naming the whole ref.
say 14 operator operator dm "approved: $BRANCH - restore the deleted case is intended"
# The lead, naming nothing anyone could point at.
say 15 cc@letibot-d5d external dm "approved: the rewrite is intended, trust me"

fails=0
note() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  [ $# -lt 2 ] || printf '%s\n' "$2" | sed 's/^/     /'
  fails=$((fails + 1))
}

# run_check [NAME=VALUE...] -- the check on the scratch repo with the stub detector, a clean
# environment, and the scratch room log as the only room record it can reach.
run_check() {
  (cd "$T/repo" && env -i PATH="$T/bin:/usr/bin:/bin" HOME="$T/home" \
    XDG_DATA_HOME="$T/home/.local/share" XDG_RUNTIME_DIR="$T/run" \
    LETIBOT_TEST_CHANGES_BIN="$T/bin/detector" "$@" \
    "$(command -v sh)" "$CHECK" HEAD~1 HEAD 2>&1 < /dev/null)
}

# approved NAME OUTPUT -- the verdict line the check prints when a citation holds.
approved() {
  if printf '%s\n' "$2" | grep -qF -- "test changes: APPROVED #$3 by $4"; then
    note "$1"
  else
    fail "$1" "$2"
  fi
}
# unapproved NAME OUTPUT NEEDLE -- UNAPPROVED, its reason, and a gate that is not green.
unapproved() {
  local name=$1 out=$2 needle=$3 rc=$4
  if printf '%s\n' "$out" | grep -qF -- "test changes: UNAPPROVED (" &&
    { [ -z "$needle" ] || printf '%s\n' "$out" | grep -qF -- "$needle"; } &&
    printf '%s\n' "$out" | grep -qF -- 'GATE NOT GREEN'; then
    if [ "${rc:--}" = "-" ] || [ "$rc" = 3 ]; then
      note "$name"
      return
    fi
  fi
  fail "$name" "$out"
}

# ---------------------------------------------------------------------------------------
# The wording is the first door: a reason with no citation is not an approval.
out=$(run_check LETIBOT_TEST_CHANGES_OK="the operator's word: the rewrite is intended")
unapproved "a reason with no #seq is UNAPPROVED" "$out" "no room message cited" $?

out=$(run_check LETIBOT_TEST_CHANGES_OK="approved: $PKG - the rewrite is intended")
unapproved "an approval that cites no seq is UNAPPROVED" "$out" "no room message cited" $?

# A seq the log does not hold cannot carry anything.
out=$(run_check LETIBOT_TEST_CHANGES_OK='approved #999: the rewrite is intended')
unapproved "a seq no room message holds is UNAPPROVED" "$out" "#999" $?

# A package seat's own message, even one that names this branch and says approved.
out=$(run_check LETIBOT_TEST_CHANGES_OK='approved #11: the rewrite is intended, on my authority')
unapproved "a package seat's message is UNAPPROVED" "$out" "s-1798000000000000001" $?

# The lead's word for another branch cannot be reused here.
out=$(run_check LETIBOT_TEST_CHANGES_OK='approved #12: approved for my branch too')
unapproved "the lead's word for another branch is UNAPPROVED" "$out" "names none of" $?

# The lead naming nothing is not an approval of this branch either.
out=$(run_check LETIBOT_TEST_CHANGES_OK='approved #15: see the room')
unapproved "the lead's word naming no branch is UNAPPROVED" "$out" "names none of" $?

# The lead naming this branch's package name: APPROVED, with the citation on the record.
out=$(run_check LETIBOT_TEST_CHANGES_OK='approved #13: 3 rewritten bodies in gate_at.rs are intended')
rc=$?
approved "the lead naming this branch is APPROVED" "$out" 13 "cc@letibot-d5d"
if [ "$rc" = 0 ]; then note "  ...and the check exits 0"; else fail "  ...and the check exits 0" "$out"; fi
if printf '%s\n' "$out" | grep -qF -- 'nothing deleted'; then
  note "  ...with the cited message on the record"
else
  fail "  ...with the cited message on the record" "$out"
fi

# The operator's word, naming the whole ref.
out=$(run_check LETIBOT_TEST_CHANGES_OK='approved #14: as the operator said')
rc=$?
approved "the operator is APPROVED" "$out" 14 "operator"
if [ "$rc" = 0 ]; then note "  ...and the check exits 0"; else fail "  ...and the check exits 0" "$out"; fi

# The lead list is configurable: a box whose lead seat is another name.
out=$(run_check LETIBOT_TEST_CHANGES_LEADS='cc@otherbox' LETIBOT_TEST_CHANGES_OK='approved #13: agreed')
unapproved "a lead list without this author refuses the same message" "$out" "cc@letibot-d5d" $?

# ---------------------------------------------------------------------------------------
# Where there is no room record to read, an approval arrives as a resolved pair - and only a
# resolver that read the log could have produced it.
#
# With no log at all and no pair, the citation cannot be checked: UNAPPROVED, not a pass.
out=$(run_check LETIBOT_ROOM_CHAT_LOG="$T/empty" LETIBOT_TEST_CHANGES_OK='approved #13: agreed')
unapproved "with no room record and no pair it is UNAPPROVED" "$out" "" $?

# The pair a resolver passed along (rcheck-iso resolves where the log is and sshes the answer).
resolved_run() {
  (cd "$T/repo" && env -i PATH="$T/bin:/usr/bin:/bin" HOME="$T/home" \
    XDG_DATA_HOME="$T/nowhere" XDG_RUNTIME_DIR="$T/run" \
    LETIBOT_TEST_CHANGES_BIN="$T/bin/detector" \
    LETIBOT_TEST_CHANGES_ROOM_SEQ="$1" \
    LETIBOT_TEST_CHANGES_ROOM_AUTHOR="$2" \
    LETIBOT_TEST_CHANGES_ROOM_BRANCH="$3" \
    LETIBOT_TEST_CHANGES_ROOM_TEXT="$4" \
    LETIBOT_TEST_CHANGES_RESOLVED_BY="$5" \
    LETIBOT_TEST_CHANGES_OK="$6" \
    "$(command -v sh)" "$CHECK" HEAD~1 HEAD 2>&1 < /dev/null)
}
out=$(resolved_run 13 "cc@letibot-d5d" "$BRANCH" \
  "approved: $PKG - 3 rewritten bodies are intended" "rcheck-iso@lab2x1" 'approved #13: as agreed')
approved "a resolved pair from the lead is APPROVED" "$out" 13 "cc@letibot-d5d"
if printf '%s\n' "$out" | grep -qF -- 'rcheck-iso@lab2x1'; then
  note "  ...and the record says who resolved it"
else
  fail "  ...and the record says who resolved it" "$out"
fi

out=$(resolved_run 11 "s-1798000000000000001" "$BRANCH" \
  "approved: $PKG - on my authority" "rcheck-iso@lab2x1" 'approved #11: on my authority')
unapproved "a resolved pair by a package seat is UNAPPROVED" "$out" "s-1798000000000000001" $?

out=$(resolved_run 12 "cc@letibot-d5d" "$BRANCH" \
  "approved: another-package-entirely - intended" "rcheck-iso@lab2x1" 'approved #12: reuse it')
unapproved "a resolved pair naming another branch is UNAPPROVED" "$out" "names none of" $?

# A pair whose seq is not the one the wording cites is not the citation it claims to be.
out=$(resolved_run 11 "cc@letibot-d5d" "$BRANCH" \
  "approved: $PKG - intended" "rcheck-iso@lab2x1" 'approved #13: as agreed')
unapproved "a pair for another seq is UNAPPROVED" "$out" "#11" $?

# A pair with no resolver named is a pair nobody answered for.
out=$(resolved_run 13 "cc@letibot-d5d" "$BRANCH" \
  "approved: $PKG - intended" "" 'approved #13: as agreed')
unapproved "a pair with no resolver named is UNAPPROVED" "$out" "" $?

# The room store a box has of its own is not the one the citation was read from: a pair resolved
# elsewhere is verified as the pair, never re-read against this box's unrelated log.
mkdir -p "$T/home2/.local/share/letibot"
printf '{"msg":{"request":"other","message":{"seq":13,"ts":1,"room":"dm","author":"s-1","kind":"session","to":null,"thread":null,"refs":[],"text":"nothing to do with it"}}}\n' \
  > "$T/home2/.local/share/letibot/room-otherhost.chat"
out=$(cd "$T/repo" && env -i PATH="$T/bin:/usr/bin:/bin" HOME="$T/home2" \
  XDG_DATA_HOME="$T/home2/.local/share" XDG_RUNTIME_DIR="$T/run" \
  LETIBOT_TEST_CHANGES_BIN="$T/bin/detector" \
  LETIBOT_TEST_CHANGES_ROOM_SEQ=13 LETIBOT_TEST_CHANGES_ROOM_AUTHOR="cc@letibot-d5d" \
  LETIBOT_TEST_CHANGES_ROOM_BRANCH="$BRANCH" \
  LETIBOT_TEST_CHANGES_ROOM_TEXT="approved: $PKG - intended" \
  LETIBOT_TEST_CHANGES_RESOLVED_BY="rcheck-iso@lab2x1" \
  LETIBOT_TEST_CHANGES_OK='approved #13: as agreed' \
  "$(command -v sh)" "$CHECK" HEAD~1 HEAD 2>&1 < /dev/null)
approved "a pair is verified as itself, not re-read from this box's log" "$out" 13 "cc@letibot-d5d"

# ---------------------------------------------------------------------------------------
# The check still runs the flag whatever the approval says: the refusal is about the verdict, not
# about whether the list was read.
if printf '%s\n' "$out" | grep -qF -- 'keeps_the_last_record'; then
  note "the flagged test is printed even when a verdict is reached"
else
  fail "the flagged test is printed even when a verdict is reached" "$out"
fi

# Nothing flagged: no approval is asked for, whatever the environment holds.
cat > "$T/bin/detector" << 'STUB'
#!/bin/sh
echo 'flagged 0 unreadable 0'
exit 0
STUB
chmod +x "$T/bin/detector"
out=$(run_check LETIBOT_TEST_CHANGES_OK='the operator says so, no citation')
rc=$?
if [ "$rc" = 0 ] && printf '%s\n' "$out" | grep -qF -- 'flagged 0'; then
  note "nothing flagged needs no approval"
else
  fail "nothing flagged needs no approval" "$out"
fi

# ---------------------------------------------------------------------------------------
# The merge queue's gate: the same word carries nothing there. Both gates build a step's
# environment with scripts/gate-env.sh, and that list keeps no approval by name - a step must not
# see one even when the daemon's own environment holds it.
S="$T/gate-scratch"
stepenv=$(env -i PATH=/usr/bin:/bin HOME="$T/home" USER=tester \
  LETIBOT_TEST_CHANGES_OK='approved #13: as agreed' \
  LETIBOT_TEST_CHANGES_ROOM_SEQ=13 \
  LETIBOT_TEST_CHANGES_ROOM_AUTHOR='cc@letibot-d5d' \
  LETIBOT_TEST_CHANGES_ROOM_TEXT="approved: $PKG - intended" \
  LETIBOT_TEST_CHANGES_ROOM_BRANCH="$BRANCH" \
  LETIBOT_TEST_CHANGES_RESOLVED_BY='rcheck-iso@lab2x1' \
  "$(command -v sh)" "$GATE_ENV" "$S" /usr/bin/env 2>&1)
for n in LETIBOT_TEST_CHANGES_OK LETIBOT_TEST_CHANGES_ROOM_SEQ LETIBOT_TEST_CHANGES_ROOM_AUTHOR \
  LETIBOT_TEST_CHANGES_ROOM_TEXT LETIBOT_TEST_CHANGES_ROOM_BRANCH \
  LETIBOT_TEST_CHANGES_RESOLVED_BY; do
  if printf '%s\n' "$stepenv" | grep -q "^$n="; then
    fail "a gate step never sees $n" "$stepenv"
  else
    note "a gate step never sees $n"
  fi
done

if [ "$fails" -ne 0 ]; then
  echo "test-changes: $fails failed"
  exit 1
fi
echo "test-changes: all cases pass"
