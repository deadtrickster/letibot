#!/usr/bin/env bash
# intake: what is open that this loop has not looked at, and the head it looked at last.
#
#   intake.sh scan --state FILE [--keyword WORD] [--all] --repo owner/name [--repo ...] \
#                  --out DIR --run RUN --node NODE
#   intake.sh mark --state FILE --key owner/name#1807 --sha 26c7325 --out DIR --run RUN --node NODE
#
# `scan` reads GitHub and prints one JSON object on stdout: the items that are new, whose head
# moved, or that were reported and never finished. `mark` writes a head back as reviewed.
#
# The state is one file of tab-separated lines, and it is the only memory this loop has:
#
#   owner/repo#1807	26c7325fe0e0	pending
#
# `pending` means intake reported the item and no review finished, so the next run reports it again.
# That is the whole reason a run that dies in the middle loses nothing. `done` means a draft was
# written, checked, and put in front of the operator.
#
# Read-only against GitHub: the verbs here are `api`, and `gh`'s own `--jq` does the parsing, so
# this script needs neither jq nor python. stdout is the one JSON line; the human log goes to
# stderr and to the file named in `log_paths`.
set -euo pipefail

# Milliseconds since the epoch, without assuming `date` has %3N on every box.
now_ms() {
  local n
  n=$(date +%s%3N 2>/dev/null || true)
  case "$n" in
    '' | *[!0-9]*) printf '%s000' "$(date +%s)" ;;
    *) printf '%s' "$n" ;;
  esac
}

# A string as a JSON string. A pull request title is whatever an author typed, so the two characters
# that would break the line are escaped and the ones a TSV cannot carry are folded to spaces.
jstr() {
  local s=${1-}
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\t'/ }
  s=${s//$'\r'/ }
  s=${s//$'\n'/ }
  printf '%s' "$s"
}

# One field of a tab-separated state line, empty when there is no line.
field() {
  local line=${1-} want=$2 parts
  [ -n "$line" ] || {
    printf ''
    return 0
  }
  IFS=$'\t' read -r -a parts <<<"$line"
  printf '%s' "${parts[$((want - 1))]-}"
}

# Does the needle appear in the haystack, case-insensitively. A function rather than `grep -i` so a
# value that begins with a dash is data and not an option.
matches() {
  local needle=${1,,} hay=${2,,}
  case "$hay" in *"$needle"*) return 0 ;; esac
  return 1
}

mode=${1:-}
case "$mode" in scan | mark) : ;; *)
  echo "intake.sh: say scan or mark" >&2
  exit 2
  ;;
esac
shift || true

state=""
keyword=""
report_all=false
run=""
node=intake
node_label=""
out=""
repos=()
key=""
sha=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --state)
      state=$2
      shift 2
      ;;
    --out)
      out=$2
      shift 2
      ;;
    --run)
      run=$2
      shift 2
      ;;
    --node)
      node=$2
      shift 2
      ;;
    --node-label)
      node_label=$2
      shift 2
      ;;
    --keyword)
      keyword=$2
      shift 2
      ;;
    --all)
      report_all=true
      shift
      ;;
    --repo)
      repos+=("$2")
      shift 2
      ;;
    --key)
      key=$2
      shift 2
      ;;
    --sha)
      sha=$2
      shift 2
      ;;
    *)
      echo "intake.sh: $1 is not one of its words" >&2
      exit 2
      ;;
  esac
done

# The file is named by the slug; the evidence names the node the way the run's result does.
[ -n "$node_label" ] || node_label=$node

[ -n "$state" ] || {
  echo "intake.sh: --state is required" >&2
  exit 2
}
{ [ -n "$out" ] && [ -n "$run" ]; } || {
  echo "intake.sh: --out and --run are required" >&2
  exit 2
}

log_dir="$out/$run"
mkdir -p "$log_dir"
log="$log_dir/$node.log"
json_out="$log_dir/$node.json"
started=$(now_ms)

# The lock file lives beside the state file, so that folder has to exist before either is opened.
# Making it here means a first run needs no step of its own.
mkdir -p "$(dirname "$state")"

# The state line for a key, if there is one. One grep per open item: the file is a few hundred lines
# at most, and a format a person can read with `cut` is worth more than a lookup table.
state_line() {
  [ -f "$state" ] || return 0
  grep -F -m1 -- "$1	" "$state" || true
}

# One writer at a time on the state file. The loop walks up to `--max` items at once and every chain
# ends in a `mark`, so two of them can be in here in the same moment, and a read-modify-write that
# overlaps hands back a file with one of them missing: that item is reviewed again two hours later,
# and the run says nothing about it. `flock` is the primitive — the kernel drops it when the writer
# dies, so there is no stale lock to judge and no age to guess at. A `mkdir` lock was tried first and
# measured: sixteen marks at once still lost up to eight lines, because two waiters were handed the
# directory in the same millisecond.
state_lock() {
  if ! exec 9>>"$state.lock"; then
    echo "intake.sh: cannot open $state.lock; the state file's folder is not writable" >&2
    exit 1
  fi
  if ! flock -w 150 9; then
    echo "intake.sh: $state has been held for 150s by another writer; this run will not guess at it" >&2
    exit 1
  fi
}

state_unlock() {
  flock -u 9 2>/dev/null || true
  exec 9>&- 2>/dev/null || true
}

if [ "$mode" = "mark" ]; then
  { [ -n "$key" ] && [ -n "$sha" ]; } || {
    echo "intake.sh mark: --key and --sha are required" >&2
    exit 2
  }
  state_lock
  tmp="$state.tmp.$$"
  : >"$tmp"
  if [ -f "$state" ]; then
    grep -F -v -- "$key	" "$state" >>"$tmp" || true
  fi
  printf '%s\t%s\tdone\n' "$key" "$sha" >>"$tmp"
  mv "$tmp" "$state"
  state_unlock
  printf 'intake: %s at %s is reviewed and written back\n' "$key" "$sha" >>"$log"
  printf '{"schema":1,"node":"%s","kind":"command","stage":"mark","status":"pass","key":"%s","sha":"%s","state":"%s","commands":[{"argv":"intake.sh mark %s","exit":0,"elapsed_ms":%s}],"log_paths":["%s"],"started_ms":%s,"elapsed_ms":%s,"why":""}\n' \
    "$(jstr "$node_label")" "$(jstr "$key")" "$(jstr "$sha")" "$(jstr "$state")" "$(jstr "$key")" \
    "$(($(now_ms) - started))" "$(jstr "$log")" "$started" "$(($(now_ms) - started))" |
    tee "$json_out"
  exit 0
fi

{ [ "${#repos[@]}" -gt 0 ]; } || {
  echo "intake.sh scan: at least one --repo is required" >&2
  exit 2
}

items=""
new=0
updated=0
open_items=0
# What the new state file will hold: one line per open item, with the status it had. `keep` is a
# newline-joined list, and the file is small enough that a substring test on it is the honest index.
keep=""
# The keys this scan has already reported. GitHub's `/issues` endpoint answers with pull requests as
# well, so one number can arrive from both listings; whichever loop sees it first owns it, and a
# second chain for the same item would write over the first one's draft.
reported_keys="|"

keep_one() {
  # One line per key, whatever the listings said. A key seen twice replaces its line rather than
  # adding one: `state_line` reads the first match and `mark` writes one `done` for the key, so two
  # lines for `repo#1807` would be one reviewed item that silently stands for the other.
  if [ -n "$keep" ] && printf '%s' "$keep" | grep -qF -- "$1	"; then
    keep=$(printf '%s' "$keep" | grep -F -v -- "$1	")
    [ -n "$keep" ] && keep+=$'\n'
  fi
  keep+="$1	$2	$3"$'\n'
}

# A pull request or an issue is reported when it is new, when its head moved, or when it was
# reported and never finished. `--all` reports every open one, which is what a first run wants.
report() {
  local reason=$1
  [ "$report_all" = true ] && return 0
  [ -n "$reason" ]
}

# The keyword is how a busy repository comes down to the items someone is waiting on. A title that
# matches is enough; otherwise the changed paths are asked for, and only for the items that need it.
# An issue has no diff, so its title is the whole text.
keyword_hits() {
  local repo=$1 number=$2 kind=$3 title=$4 files
  [ -n "$keyword" ] || return 0
  matches "$keyword" "$title" && return 0
  [ "$kind" = "pr" ] || return 1
  files=$(gh api --paginate "repos/$repo/pulls/$number/files?per_page=100" \
    --jq '.[].filename' 2>>"$log" || true)
  matches "$keyword" "$files"
}

for repo in "${repos[@]}"; do
  printf 'intake: reading the open pull requests of %s\n' "$repo" >>"$log"
  if ! pulls=$(gh api --paginate "repos/$repo/pulls?state=open&per_page=100" \
    --jq '.[] | [(.number|tostring), .head.sha, (.user.login // "ghost"), .html_url, (.title // "")] | @tsv' \
    2>>"$log"); then
    printf 'intake: gh could not read the pull requests of %s\n' "$repo" >>"$log"
    exit 1
  fi
  while IFS=$'\t' read -r number head author url title; do
    [ -n "${number:-}" ] || continue
    open_items=$((open_items + 1))
    item_key="$repo#$number"
    line=$(state_line "$item_key")
    old_sha=$(field "$line" 2)
    old_status=$(field "$line" 3)
    reason=""
    if [ -z "$line" ]; then
      reason=new
      new=$((new + 1))
    elif [ "$old_sha" != "$head" ]; then
      reason=updated
      updated=$((updated + 1))
    elif [ "$old_status" != "done" ]; then
      reason=unfinished
    fi
    if ! keyword_hits "$repo" "$number" pr "$title"; then
      keep_one "$item_key" "$head" "${old_status:-pending}"
      continue
    fi
    if ! report "$reason"; then
      keep_one "$item_key" "$head" "${old_status:-pending}"
      continue
    fi
    items+=$(printf '{"repo":"%s","number":%s,"kind":"pr","head":"%s","author":"%s","url":"%s","title":"%s","seen":"%s"},' \
      "$(jstr "$repo")" "$number" "$(jstr "$head")" "$(jstr "$author")" "$(jstr "$url")" \
      "$(jstr "$title")" "${reason:-new}")
    keep_one "$item_key" "$head" pending
    reported_keys+="|$item_key|"
  done <<<"$pulls"

  printf 'intake: reading the open issues of %s\n' "$repo" >>"$log"
  # GitHub's `/issues` endpoint answers with pull requests as well: every PR is an issue there, and
  # what says so is the `pull_request` key. `pull` is not that key, and filtering on it lets every
  # open PR through a second time as an "issue" with no head, which then overwrites the PR's draft
  # and writes its state line. Measured on the 2027-01-02 tick: 2 PRs and 3 issues came back as 7.
  if ! issues=$(gh api --paginate "repos/$repo/issues?state=open&per_page=100" \
    --jq '.[] | select(has("pull_request") | not) | [(.number|tostring), (.user.login // "ghost"), .html_url, (.title // "")] | @tsv' \
    2>>"$log"); then
    printf 'intake: gh could not read the issues of %s\n' "$repo" >>"$log"
    exit 1
  fi
  while IFS=$'\t' read -r number author url title; do
    [ -n "${number:-}" ] || continue
    item_key="$repo#$number"
    case "$reported_keys" in
      *"|$item_key|"*) continue ;;
    esac
    open_items=$((open_items + 1))
    line=$(state_line "$item_key")
    old_status=$(field "$line" 3)
    reason=""
    if [ -z "$line" ]; then
      reason=new
      new=$((new + 1))
    elif [ "$old_status" != "done" ]; then
      reason=unfinished
    fi
    if ! keyword_hits "$repo" "$number" issue "$title"; then
      keep_one "$item_key" "none" "${old_status:-pending}"
      continue
    fi
    if ! report "$reason"; then
      keep_one "$item_key" "none" "${old_status:-pending}"
      continue
    fi
    items+=$(printf '{"repo":"%s","number":%s,"kind":"issue","head":"none","author":"%s","url":"%s","title":"%s","seen":"%s"},' \
      "$(jstr "$repo")" "$number" "$(jstr "$author")" "$(jstr "$url")" "$(jstr "$title")" \
      "${reason:-new}")
    keep_one "$item_key" none pending
  done <<<"$issues"
done

# The new state: every open item as this scan saw it, plus the lines of items that are no longer
# open and were never finished. A pull request that was closed before anyone looked at it stays on
# the list until somebody does; everything else falls off, which is what keeps the file small.
state_lock
tmp="$state.tmp.$$"
: >"$tmp"
if [ -f "$state" ]; then
  while IFS=$'\t' read -r k s status; do
    [ -n "${k:-}" ] || continue
    [ "${status:-pending}" = "done" ] && continue
    case "$keep" in
      *"$k	"*) ;;
      *) printf '%s\t%s\t%s\n' "$k" "$s" "${status:-pending}" >>"$tmp" ;;
    esac
  done <"$state"
fi
if [ -n "$keep" ]; then
  printf '%s' "$keep" >>"$tmp"
fi
mv "$tmp" "$state"
state_unlock

items=${items%,}
printf '{"schema":1,"node":"%s","kind":"command","stage":"scan","status":"pass","new":%s,"updated":%s,"seen":%s,"commands":[{"argv":"gh api --paginate repos/<repo>/pulls?state=open and .../issues?state=open","exit":0,"elapsed_ms":%s}],"log_paths":["%s"],"path":"%s","items":[%s],"started_ms":%s,"elapsed_ms":%s,"why":""}\n' \
  "$(jstr "$node_label")" "$new" "$updated" "$open_items" "$(($(now_ms) - started))" "$(jstr "$log")" \
  "$(jstr "$state")" "$items" "$started" "$(($(now_ms) - started))" |
  tee "$json_out"
