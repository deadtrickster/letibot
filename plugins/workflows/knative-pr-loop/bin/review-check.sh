#!/usr/bin/env bash
# review-check.sh: the draft file, checked rather than trusted.
#
#   review-check.sh --path FILE [--min-bytes 200] [--latest FILE] --out DIR --run RUN --node NODE
#
# A session answering `{"path": "..."}` has made a claim. This node is the loop checking it: the file
# is there, it is not empty, it is the file we asked for, and here is its hash so a run page can show
# whether it changed since. The loop reports a draft only when this said so.
#
# It reads the file and writes nothing to it, and it never touches GitHub: posting the draft is the
# operator's decision, made off the file, not this loop's action. stdout is the one JSON line.
set -euo pipefail

now_ms() {
  local n
  n=$(date +%s%3N 2>/dev/null || true)
  case "$n" in
    '' | *[!0-9]*) printf '%s000' "$(date +%s)" ;;
    *) printf '%s' "$n" ;;
  esac
}

jstr() {
  local s=${1-}
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\t'/ }
  s=${s//$'\r'/ }
  s=${s//$'\n'/ }
  printf '%s' "$s"
}

path=""
min_bytes=200
latest=""
out=""
run=""
node="check-draft"
node_label=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --path)
      path=$2
      shift 2
      ;;
    --min-bytes)
      min_bytes=$2
      shift 2
      ;;
    --latest)
      latest=$2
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
    *)
      echo "review-check.sh: $1 is not one of its words" >&2
      exit 2
      ;;
  esac
done

# The file is named by the slug; the evidence names the node the way the run's result does.
[ -n "$node_label" ] || node_label=$node

for pair in "path=$path" "out=$out" "run=$run"; do
  [ -n "${pair#*=}" ] || {
    echo "review-check.sh: --${pair%%=*} is required" >&2
    exit 2
  }
done

log_dir="$out/$run"
mkdir -p "$log_dir"
json_out="$log_dir/$node.json"
log="$log_dir/$node.log"
started=$(now_ms)

status=pass
why=""
bytes=0
hash=""
first=""

if [ ! -f "$path" ]; then
  status=missing
  why="the draft file is not there: $path"
elif ! [ -r "$path" ]; then
  status=fail
  why="the draft file is not readable: $path"
else
  bytes=$(wc -c <"$path" | tr -d '[:space:]')
  hash=$(sha256sum "$path" 2>/dev/null | cut -c1-64 || shasum -a 256 "$path" | cut -c1-64)
  first=$(head -1 "$path")
  if [ "$bytes" -lt "$min_bytes" ]; then
    status=fail
    why="the draft is $bytes bytes, under the $min_bytes this loop will call a review: $path"
  fi
fi

printf 'review-check: %s %s (%s bytes)\n' "$status" "$path" "$bytes" >>"$log"

# The pointer moves only on a pass: a run page reads `<name>.latest.md`, and a draft that is short or
# missing must not pull that pointer off the newest real review onto nothing.
if [ "$status" = pass ] && [ -n "$latest" ]; then
  mkdir -p "$(dirname -- "$latest")"
  if ln -sfn "$path" "$latest" 2>>"$log"; then
    printf 'review-check: %s -> %s\n' "$latest" "$path" >>"$log"
  else
    printf 'review-check: could not point %s at the draft\n' "$latest" >>"$log"
  fi
fi
elapsed=$(($(now_ms) - started))

# `missing` and `fail` are the node's answer, and the exit code says so too: 0 only when the file is
# what it should be. The workflow reads the JSON either way, so the reason is never lost.
printf '{"schema":1,"node":"%s","kind":"command","stage":"check draft","status":"%s","path":"%s","latest":"%s","bytes":%s,"sha256":"%s","first_line":"%s","min_bytes":%s,"commands":[{"argv":"wc -c, sha256sum and head -1 of the draft","exit":0,"elapsed_ms":%s}],"log_paths":["%s"],"started_ms":%s,"elapsed_ms":%s,"why":"%s"}\n' \
  "$(jstr "$node_label")" "$status" "$(jstr "$path")" "$(jstr "$latest")" "$bytes" "$(jstr "$hash")" "$(jstr "$first")" \
  "$min_bytes" "$elapsed" "$(jstr "$log")" "$started" "$elapsed" "$(jstr "$why")" |
  tee "$json_out"

[ "$status" = pass ] || exit 1
