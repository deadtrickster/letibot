#!/usr/bin/env bash
# shellcheck disable=SC2015 # every check here is `COND && note || fail`; note and fail both answer 0, so the arms are exclusive
# **What can be proved about the Knative review loop with no VM, no GitHub and no cargo.** The loop
# (`plugins/workflows/knative-pr-loop/`, `docs/design/knative-pr-loop.md`) is one wasm guest and four
# bash scripts. `crates/letibot/tests/workflow_knative.rs` drives the guest against fakes and parses
# its manifest; what that cannot reach is the bash half — the script that writes the firecode argv,
# the one that refuses a trusted guest, the draft check and the state file — and the drift between
# the DAG the guest defines and the one the design doc prints. So this suite runs those scripts for
# real. Nothing here starts a VM, calls `gh` or builds anything: the `gh` a case needs is a stub.
#
#   tests/knative-pr-loop.sh      # from the repo root; exits non-zero on a failure
set -u

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
LOOP="$ROOT/plugins/workflows/knative-pr-loop"
BIN="$LOOP/bin"
DOC="$ROOT/docs/design/knative-pr-loop.md"
BASH="$(command -v bash)"

fails=0
checks=0
note() {
  checks=$((checks + 1))
  echo "ok   $1"
}
fail() {
  checks=$((checks + 1))
  echo "FAIL $1"
  [ -n "${2:-}" ] && printf '%s\n' "$2" | sed 's/^/     /'
  fails=$((fails + 1))
}

# A scratch tree for the state file, the drafts and the evidence, gone when the suite is done.
tmp=$(mktemp -d "${TMPDIR:-/tmp}/knative-loop-suite.XXXXXX") || {
  echo "knative-pr-loop: cannot make a scratch directory"
  exit 1
}
trap 'rm -rf "$tmp"' EXIT

# has TEXT PATTERN -- TEXT holds PATTERN as plain text. A function rather than `grep -q` so a pattern
# that begins with a dash is data and not an option.
has() { case "$1" in *"$2"*) return 0 ;; *) return 1 ;; esac }

# file_has FILE PATTERN -- the same question asked of a file's bytes.
file_has() { grep -qF -- "$2" "$1" 2>/dev/null; }

# run_it COMMAND... -- joined output in `out`, exit code in `rc`. The suites' cases are all "this is
# refused, and says so", which is one shape worth a helper.
out=""
rc=0
run_it() {
  rc=0
  out=$("$@" 2>&1) || rc=$?
}

# A `gh` that answers nothing: the loop must treat an unreadable GitHub as a red node, and the stub
# is what proves that without a token or a network. First on PATH, so it shadows the real one.
mkdir -p "$tmp/stub"
printf '#!/usr/bin/env bash\nexit 3\n' >"$tmp/stub/gh"
chmod +x "$tmp/stub/gh"

# ---------------------------------------------------------------------------------------
# The four scripts parse. One that does not is a node that dies at the shell and leaves no evidence,
# which is the worst way for a loop to fail: silently, with nothing in the run page.
for f in vm.sh guest.sh intake.sh review-check.sh; do
  if bash -n "$BIN/$f" 2>"$tmp/parse"; then
    note "bin/$f parses"
  else
    fail "bin/$f parses" "$(cat "$tmp/parse")"
  fi
done

# ---------------------------------------------------------------------------------------
# The rule the design rests on, run rather than read. A guest that was not started with `--untrusted`
# must be refused before it touches a word of a pull request's tree (firecode #13986), and the
# refusal must be the only thing it prints, so a wrapper cannot mistake a partial run for a node.
printf 'FIRECODE_UNTRUSTED=0\n' >"$tmp/marker-zero"

run_it env FIRECODE_RUN_ENV="$tmp/marker-absent" "$BASH" "$BIN/guest.sh" checkout \
  --dir "$tmp/src" --pr 1807 --repo knative-extensions/eventing-rabbitmq
{ [ "$rc" -eq 2 ] && has "$out" '"event":"refused"' && has "$out" '--untrusted' &&
  ! has "$out" '"event":"env"'; } &&
  note "guest.sh refuses a guest with no marker file, and prints nothing before it" ||
  fail "guest.sh refuses a guest with no marker file" "exit $rc, output: $out"

run_it env FIRECODE_RUN_ENV="$tmp/marker-zero" "$BASH" "$BIN/guest.sh" unit --dir "$tmp/src"
{ [ "$rc" -eq 2 ] && has "$out" '"event":"refused"' && ! has "$out" '"event":"env"'; } &&
  note "a marker that says FIRECODE_UNTRUSTED=0 is refused as loudly as no marker" ||
  fail "a marker that says FIRECODE_UNTRUSTED=0 is refused" "exit $rc, output: $out"

run_it "$BASH" "$BIN/guest.sh" build --dir "$tmp/src"
{ [ "$rc" -eq 2 ] && has "$out" 'not one of its words'; } &&
  note "guest.sh has no stage outside its own list" ||
  fail "guest.sh has no stage outside its own list" "exit $rc, output: $out"

# ---------------------------------------------------------------------------------------
# vm.sh is the only place the firecode flags are written, and every call it writes is untrusted.
# These are read off the file rather than run: running them would boot a VM.
writers=$(grep -lE '^ *firecode (up|exec|down) ' "$BIN"/*.sh 2>/dev/null |
  sed "s|$BIN/||" | tr '\n' ' ')
[ "$writers" = "vm.sh " ] &&
  note "vm.sh is the only script that writes a firecode argv" ||
  fail "vm.sh is the only script that writes a firecode argv" "these write one: $writers"

red=$(grep -E '^ *firecode (up|exec) ' "$BIN/vm.sh" | grep -v -- '--untrusted' || true)
[ -z "$red" ] && note "every firecode up and exec vm.sh writes carries --untrusted" ||
  fail "every firecode up and exec vm.sh writes carries --untrusted" "$red"

red=$(grep -E '^ *firecode ' "$BIN/vm.sh" | grep -E -- '--no-jail|rsync|scp ' || true)
[ -z "$red" ] && note "vm.sh jails the guest and copies nothing out of it" ||
  fail "vm.sh jails the guest and copies nothing out of it" "$red"

grep -qE '^kernel=k8s$' "$BIN/vm.sh" && note "the cluster kernel is vm.sh's default, not a request" ||
  fail "the cluster kernel is vm.sh's default, not a request"

run_it "$BASH" "$BIN/vm.sh" up --no-jail --run r --node n --out "$tmp/out" --project "$tmp/p"
{ [ "$rc" -eq 2 ] && has "$out" 'not one of its words'; } &&
  note "--no-jail is refused by vm.sh before any VM is started" ||
  fail "--no-jail is refused by vm.sh before any VM is started" "exit $rc, output: $out"

run_it "$BASH" "$BIN/vm.sh" bogus --run r --node n --out "$tmp/out" --project "$tmp/p"
{ [ "$rc" -eq 2 ] && has "$out" 'say up, down'; } && note "vm.sh names the stages it knows" ||
  fail "vm.sh names the stages it knows" "exit $rc, output: $out"

# A node with no place to put its evidence is refused rather than run: the evidence is the point.
run_it "$BASH" "$BIN/vm.sh" up --node n --out "$tmp/out" --project "$tmp/p"
{ [ "$rc" -eq 2 ] && has "$out" '--run is required'; } &&
  note "vm.sh refuses a node with no --run instead of writing evidence nobody will read" ||
  fail "vm.sh refuses a node with no --run" "exit $rc, output: $out"

# The worktree question, asked of git. `[ -d "$project/.git" ]` reads a linked worktree as "no repo"
# (its `.git` is a 92-byte `gitdir:` file) and then clones into a directory that exists, which git
# answers with 128. Both PR chains died that way on the 2027-01-02 tick.
file_has "$BIN/vm.sh" 'rev-parse --git-dir' &&
  note "vm.sh asks git whether the path holds a tree, so a linked worktree is not cloned over" ||
  fail "vm.sh asks git rather than the filesystem about the project path"
# shellcheck disable=SC2016 # the single quotes are the point: this is the literal text to find in vm.sh
! file_has "$BIN/vm.sh" '[ -d "$project/.git" ]' &&
  note "and the filesystem test that made it clone into an existing directory is gone" ||
  fail "vm.sh no longer tests -d \$project/.git"

# ---------------------------------------------------------------------------------------
# The draft, checked rather than trusted: a session that answered `{"path": ...}` made a claim, and
# this is the node that answers it. All three statuses, and the exit code that goes with each.
run_it "$BASH" "$BIN/review-check.sh" --path "$tmp/no-such-draft.md" --out "$tmp/out" --run r1 \
  --node check-draft --node-label "check draft eventing-rabbitmq#1807"
{ [ "$rc" -eq 1 ] && has "$out" '"status":"missing"'; } &&
  note "a draft that was never written is reported missing, not empty" ||
  fail "a draft that was never written is reported missing" "exit $rc, output: $out"

printf '# first look\n' >"$tmp/short.md"
run_it "$BASH" "$BIN/review-check.sh" --path "$tmp/short.md" --out "$tmp/out" --run r1 \
  --node check-draft --min-bytes 200
{ [ "$rc" -eq 1 ] && has "$out" '"status":"fail"' && has "$out" '"bytes":13'; } &&
  note "a thirteen-byte draft is a fail, and the byte count says why" ||
  fail "a thirteen-byte draft is a fail" "exit $rc, output: $out"

{
  printf '# First look: knative-extensions/eventing-rabbitmq#1807\n\n'
  printf 'The head this run reviewed, what the build and the cluster said, and what is still open.\n'
  printf 'Long enough by hand that the byte floor is what passes it, not an accident.\n'
} >"$tmp/draft.md"
want=$(sha256sum "$tmp/draft.md" | cut -c1-64)
run_it "$BASH" "$BIN/review-check.sh" --path "$tmp/draft.md" --out "$tmp/out" --run r1 \
  --node check-draft --node-label "check draft eventing-rabbitmq#1807" --min-bytes 200
{
  [ "$rc" -eq 0 ] && has "$out" '"status":"pass"' && has "$out" "\"sha256\":\"$want\"" &&
    has "$out" '"node":"check draft eventing-rabbitmq#1807"' &&
    has "$out" '"first_line":"# First look: knative-extensions/eventing-rabbitmq#1807"'
} && note "a real draft passes, with its hash, its first line and its human node key" ||
  fail "a real draft passes with its hash and its node key" "want sha $want; exit $rc, output: $out"

# The evidence file is where the node said it was, and it parses: a run page reads it later.
ev="$tmp/out/r1/check-draft.json"
if [ -f "$ev" ]; then
  if python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$ev" 2>"$tmp/ev-err"; then
    note "the node's evidence is JSON at the path it names"
  else
    fail "the node's evidence is JSON at the path it names" "$(cat "$tmp/ev-err")"
  fi
else
  fail "the node's evidence is JSON at the path it names" "$ev was not written"
fi

run_it "$BASH" "$BIN/review-check.sh" --nope --path "$tmp/draft.md" --out "$tmp/out" --run r1
{ [ "$rc" -eq 2 ] && has "$out" 'not one of its words'; } &&
  note "review-check.sh refuses an argument it does not know" ||
  fail "review-check.sh refuses an argument it does not know" "exit $rc, output: $out"

# The drafts folder is not versioned, so a run must not write over the last one's text: the file
# carries the run id and `<name>.latest.md` says which is newest. Only a pass moves the pointer.
ptr="$tmp/reviews/knative-eventing-rabbitmq-1807.latest.md"
run_it "$BASH" "$BIN/review-check.sh" --path "$tmp/draft.md" --out "$tmp/out" --run r1 \
  --node check-draft --min-bytes 200 --latest "$ptr"
{ [ "$rc" -eq 0 ] && has "$out" "\"latest\":\"$ptr\"" && [ "$(readlink "$ptr")" = "$tmp/draft.md" ]; } &&
  note "a passing draft moves the .latest pointer to itself" ||
  fail "a passing draft moves the .latest pointer" \
    "exit $rc, output: $out, link: $(readlink "$ptr" 2>&1)"

run_it "$BASH" "$BIN/review-check.sh" --path "$tmp/short.md" --out "$tmp/out" --run r2 \
  --node check-draft --min-bytes 200 --latest "$ptr"
{ [ "$rc" -eq 1 ] && [ "$(readlink "$ptr")" = "$tmp/draft.md" ]; } &&
  note "a draft under the byte floor does not pull the pointer off the last real review" ||
  fail "a draft under the byte floor does not move the pointer" \
    "exit $rc, link: $(readlink "$ptr" 2>&1)"

# ---------------------------------------------------------------------------------------
# The state file: one line per item, tab separated, `key  sha  status`. It is the only memory the
# loop has between runs, and a person reads it with `cut`.
state="$tmp/seen.tsv"
key="knative-extensions/eventing-rabbitmq#1807"
run_it "$BASH" "$BIN/intake.sh" mark --state "$state" --out "$tmp/out" --run r1 --node mark \
  --node-label "mark $key" --repo knative-extensions/eventing-rabbitmq --key "$key" --sha aaa111
{ [ "$rc" -eq 0 ] && has "$out" '"status":"pass"' && has "$out" "\"key\":\"$key\""; } &&
  note "mark writes the head back and says so in its evidence" ||
  fail "mark writes the head back and says so" "exit $rc, output: $out"
[ "$(<"$state")" = "$(printf '%s\taaa111\tdone' "$key")" ] &&
  note "the state line is key, sha and done, tab separated" ||
  fail "the state line is key, sha and done, tab separated" "$(cat "$state")"

run_it "$BASH" "$BIN/intake.sh" mark --state "$state" --out "$tmp/out" --run r1 --node mark \
  --repo knative-extensions/eventing-rabbitmq --key "$key" --sha bbb222
{ [ "$(wc -l <"$state" | tr -d '[:space:]')" -eq 1 ] && has "$(<"$state")" bbb222 &&
  ! has "$(<"$state")" aaa111; } &&
  note "a second mark replaces the head rather than appending a second line for the item" ||
  fail "a second mark replaces the head rather than appending" "$(cat "$state")"

# The loop walks up to `--max` items at once, so several chains can reach `mark` in the same moment.
# `mark` is a read-modify-write of the whole file, and an unlocked one loses a line: the item whose
# mark was lost is reviewed again two hours later, which is a silent, repeating cost. Sixteen at a
# time is what loses one when the write is not serialised.
conc="$tmp/conc.tsv"
: >"$conc"
pids=()
for i in $(seq 1 16); do
  "$BASH" "$BIN/intake.sh" mark --state "$conc" --out "$tmp/out" --run r3 --node "mark$i" \
    --repo knative-extensions/eventing-rabbitmq --key "knative-extensions/eventing-rabbitmq#$i" \
    --sha "sha$i" >/dev/null 2>&1 &
  pids+=("$!")
done
for p in "${pids[@]}"; do
  wait "$p"
done
keys=$(cut -f1 "$conc" | sort -u | wc -l | tr -d '[:space:]')
[ "$keys" -eq 16 ] && note "sixteen marks at once leave sixteen lines: the state write is serialised" ||
  fail "sixteen marks at once leave sixteen lines" "$keys of 16 survived: $(tr '\t' ' ' <"$conc")"

# The state file's folder is the loop's own and does not exist the first time it runs: a node that
# fails because a directory was never made is a setup step nobody remembered, not a fact about GitHub.
run_it "$BASH" "$BIN/intake.sh" mark --state "$tmp/first/run/seen.tsv" --out "$tmp/out" --run r1 \
  --node mark --repo knative-extensions/eventing-rabbitmq --key "knative-extensions/eventing-rabbitmq#1807" \
  --sha ccc333
{ [ "$rc" -eq 0 ] && [ -f "$tmp/first/run/seen.tsv" ]; } &&
  note "mark makes the state file's folder rather than failing on it" ||
  fail "mark makes the state file's folder" "exit $rc, output: $out"

run_it "$BASH" "$BIN/intake.sh"
{ [ "$rc" -eq 2 ] && has "$out" 'say scan or mark'; } && note "intake.sh needs a mode" ||
  fail "intake.sh needs a mode" "exit $rc, output: $out"

run_it "$BASH" "$BIN/intake.sh" mark --state "$state" --out "$tmp/out" --run r1
{ [ "$rc" -eq 2 ] && has "$out" '--key and --sha are required'; } &&
  note "mark without a key and a sha is refused, not a no-op" ||
  fail "mark without a key and a sha is refused" "exit $rc, output: $out"

# A GitHub that cannot be read is a red node. An empty list here would look like a quiet repository
# and the loop would mark nothing and report nothing, which is the failure nobody would notice.
run_it env "PATH=$tmp/stub:$PATH" "$BASH" "$BIN/intake.sh" scan --state "$state" \
  --out "$tmp/out" --run r2 --repo knative-extensions/eventing-rabbitmq
if [ "$rc" -eq 1 ] && grep -q 'could not read the pull requests' "$tmp/out/r2/intake.log" 2>/dev/null; then
  note "a gh that fails is a failed intake, not an empty one"
else
  fail "a gh that fails is a failed intake, not an empty one" \
    "exit $rc, output: $out, log: $(cat "$tmp/out/r2/intake.log" 2>/dev/null)"
fi

# GitHub's `/issues` endpoint answers with pull requests as well: every PR is an issue there. This
# stub *is* that answer, so the case tests the loop and not a convenient fixture: 1807 arrives twice,
# once with a head and once without, and the loop must report it once and keep one state line for it.
mkdir -p "$tmp/gh-dupe"
cat >"$tmp/gh-dupe/gh" <<'STUB'
#!/usr/bin/env bash
# Rows already in the columns intake asks for; `--jq` is not what this stub is testing.
for arg in "$@"; do
  case "$arg" in
    *pulls\?*)
      printf '1807\t26c7325fe0e0\tmdering\thttps://github.com/x/y/pull/1807\tprefetch\n'
      exit 0
      ;;
    *issues\?*)
      printf '1807\tmdering\thttps://github.com/x/y/pull/1807\tprefetch\n'
      printf '1806\tmdering\thttps://github.com/x/y/issues/1806\tprefetch capped\n'
      exit 0
      ;;
  esac
done
exit 3
STUB
chmod +x "$tmp/gh-dupe/gh"

dupe="$tmp/dupe.tsv"
run_it env "PATH=$tmp/gh-dupe:$PATH" "$BASH" "$BIN/intake.sh" scan --state "$dupe" \
  --out "$tmp/out" --run r4 --repo knative-extensions/eventing-rabbitmq
listed=$(printf '%s' "$out" | grep -c '"number":1807')
{
  [ "$rc" -eq 0 ] && [ "$listed" -eq 1 ] && [ "$(grep -c '#1807' "$dupe")" -eq 1 ] &&
    has "$(<"$dupe")" 26c7325fe0e0 && has "$out" '"number":1806,"kind":"issue"'
} && note "a pull request listed twice is reported once, and the real issue is still reported" ||
  fail "a pull request listed twice is reported once" \
    "exit $rc, listed $listed, state: $(cat "$dupe" 2>/dev/null), output: $out"

file_has "$BIN/intake.sh" 'has("pull_request")' &&
  note "the issue listing filters on the key that says a row is a pull request" ||
  fail "the issue listing filters on \`pull_request\`"
! file_has "$BIN/intake.sh" 'has("pull") | not' &&
  note "and not on \`pull\`, which is not that key and let every PR through as an issue" ||
  fail "the issue listing does not filter on \`pull\`"

# ---------------------------------------------------------------------------------------
# The doc and the definition agree. `NODES` is the one place the shape is written; the table is what
# a person reads before they run the loop, so a node in one and not the other is a lie somewhere.
if [ ! -f "$DOC" ]; then
  fail "the design doc is there" "$DOC is missing"
else
  # `suffix: "vm up"` becomes the doc's `` `vm up <tag>` ``. Read the list line by line so a two-word
  # key survives the loop.
  missing=""
  while IFS= read -r suffix; do
    [ -n "$suffix" ] || continue
    file_has "$DOC" "\`$suffix <tag>\`" || missing="$missing $suffix"
  done < <(sed -n 's/^ *suffix: "\([^"]*\)".*/\1/p' "$LOOP/src/lib.rs" | grep -v '^$')
  [ -z "$missing" ] && note "every node the guest defines is in the doc's table" ||
    fail "every node the guest defines is in the doc's table" "not in the doc:$missing"

  file_has "$DOC" "\`intake\`" && note "the doc names the intake node" ||
    fail "the doc names the intake node"

  # One entry replaces the two the operator runs today: exactly one cron line and one command line,
  # naming the loop and every path the loop says it needs.
  cron=$(grep -c 'when = "cron' "$DOC")
  [ "$cron" -eq 1 ] && note "the doc prints exactly one cron entry" ||
    fail "the doc prints exactly one cron entry" "found $cron"
  cmds=$(grep -c 'run = { command = \[' "$DOC")
  [ "$cmds" -eq 1 ] && note "and exactly one command, so one entry replaces the two" ||
    fail "and exactly one command" "found $cmds"
  entry=$(grep 'run = { command = \[' "$DOC")
  missing=""
  for word in workflow run knative-pr-loop --repo --bin --state --out --review-dir --checkout; do
    has "$entry" "$word" || missing="$missing $word"
  done
  [ -z "$missing" ] && note "the entry runs the loop with every path it requires" ||
    fail "the entry runs the loop with every path it requires" "missing:$missing"
  file_has "$DOC" '[project.knative.schedule.review-loop]' &&
    note "the entry is the one the operator pastes under [project.knative.schedule]" ||
    fail "the entry is named review-loop" "$(grep -n 'review-loop' "$DOC" | head -3)"
  # The two entries it retires are named, so a reader knows what to delete.
  file_has "$DOC" 'review-intake' && file_has "$DOC" 'review-firstlook' &&
    note "the doc names both entries this one replaces" ||
    fail "the doc names both entries this one replaces"
fi

echo "knative-pr-loop: $checks checks, $fails failed"
[ "$fails" -eq 0 ] || exit 1
